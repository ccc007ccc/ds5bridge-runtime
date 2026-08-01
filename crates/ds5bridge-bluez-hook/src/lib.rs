//! Make BlueZ publish a Bluetooth DualSense as a *wired* one.
//!
//! `hid-playstation` decides how to drive a DualSense by looking at
//! `hdev->bus`. Over Bluetooth it therefore applies the Bluetooth protocol,
//! and games see the Bluetooth report format. This project exists to give them
//! the wired one instead.
//!
//! Until now it did that by publishing a *second* device of its own and hiding
//! the first. That leaves two controllers in the system — visible in Steam and
//! in the battery panel — and two independent writers to one radio.
//!
//! There is a much smaller place to intervene. BlueZ creates its HID device by
//! writing a `UHID_CREATE2` event to `/dev/uhid`, and that event carries the
//! bus and the report descriptor as plain fields of a kernel ABI. Rewriting
//! them as they go past means BlueZ creates the device we wanted in the first
//! place, and there is only ever one.
//!
//! ## Why a preload rather than a patch
//!
//! A patched `bluetoothd` has to be built, installed over `/usr` and rebased
//! on every BlueZ release. This is a shared object that a downstream process
//! supervisor injects into the distribution's own BlueZ process.
//!
//! ## Rules
//!
//! **Fail open.** Every path that is not exactly the event we are looking for
//! calls straight through to the real function. A bug here takes Bluetooth
//! down for the whole machine, so the hook does as little as it possibly can
//! and doubts itself first.
//!
//! **Touch nothing else.** `writev` is called for every socket in the daemon.
//! The fast path is a length check and one integer comparison.

use std::collections::HashMap;
use std::os::unix::net::UnixDatagram;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};

use ds5bridge_core::protocol::output::{
    self, AUDIO_RT_ID, AUDIO_RT_LEN, AUDIO_STATUS_ID, AUDIO_STATUS_LEN, SET_STATE_BLOCK_LEN,
    SET_STATE_ID, SET_STATE_LEN,
};
use ds5bridge_core::protocol::{
    crc, mic_frame, microphone_socket_path, write_wired, BT_HIDP_INPUT_PREFIX, BT_INPUT_REPORT_ID,
    INPUT_PAYLOAD_LEN, MIC_OPUS_FRAME_LEN, WIRED_INPUT_REPORT_LEN,
};
use ds5bridge_core::usb::WIRED_REPORT_DESCRIPTOR;

/// Events used from `enum uhid_event_type`.
const UHID_DESTROY: u32 = 1;
const UHID_CREATE2: u32 = 11;
const UHID_OUTPUT: u32 = 6;
const UHID_GET_REPORT_REPLY: u32 = 10;
const UHID_INPUT2: u32 = 12;

/// A type BlueZ registers no handler for, used to make an event disappear.
///
/// `notify_handler` compares `notify->event != ev->type` and returns, so an
/// unregistered type dies harmlessly in the dispatch loop. BlueZ registers
/// only FEATURE, GET_REPORT, OUTPUT, SET_REPORT and START, so `UHID_STOP` is
/// inert. This is how a report is dropped: suppressing it by failing the
/// `read` would make BlueZ's IO callback return false and tear down the uhid
/// watch, which would be far worse than the report we are trying not to send.
const UHID_STOP: u32 = 3;

/// `struct uhid_output_req` puts the data *first*: `data[4096]` from event
/// offset 4, then a `u16` size, then the report type.
const OFF_OUTPUT_DATA: usize = 4;
const UHID_DATA_MAX: usize = 4096;
const OFF_OUTPUT_SIZE: usize = OFF_OUTPUT_DATA + UHID_DATA_MAX;

/// The wired output report id the driver now sends, since it believes it is
/// driving a USB controller.
const WIRED_OUTPUT_ID: u8 = 0x02;
const WIRED_OUTPUT_LEN: usize = 48;

/// `struct uhid_input2_req` within the packed event: a `u16` length at 4 and
/// the report itself from 6.
const OFF_INPUT_SIZE: usize = 4;
const OFF_INPUT_DATA: usize = 6;

/// `struct uhid_get_report_reply_req` starts after the event type: request id,
/// error, size, then the report bytes.
const OFF_GET_REPORT_ERROR: usize = 8;
const OFF_GET_REPORT_SIZE: usize = 10;
const OFF_GET_REPORT_DATA: usize = 12;

const FEATURE_CRC_SEED: u8 = 0xA3;

/// Bit 1 of the Bluetooth sequence byte marks a microphone audio frame.
const MIC_AUDIO_FLAG: u8 = 0x02;

/// Offsets of `struct uhid_create2_req` within a packed `struct uhid_event`,
/// which is a kernel ABI and therefore fixed:
///
/// ```text
/// 0    u32  type
/// 4    u8   name[128]
/// 132  u8   phys[64]
/// 196  u8   uniq[64]
/// 260  u16  rd_size
/// 262  u16  bus
/// 264  u32  vendor
/// 268  u32  product
/// 272  u32  version
/// 276  u32  country
/// 280  u8   rd_data[4096]
/// ```
const OFF_NAME: usize = 4;
const NAME_LEN: usize = 128;
const OFF_UNIQ: usize = 196;
const UNIQ_LEN: usize = 64;
const OFF_RD_SIZE: usize = 260;
const OFF_BUS: usize = 262;
const OFF_VENDOR: usize = 264;
const OFF_PRODUCT: usize = 268;
const OFF_VERSION: usize = 272;
const OFF_COUNTRY: usize = 276;
const OFF_RD_DATA: usize = 280;
/// Enough of the event to hold every field above plus the descriptor.
const MIN_CREATE2_LEN: usize = OFF_RD_DATA;

const BUS_USB: u16 = 0x03;
const SONY: u32 = 0x054C;
const DUALSENSE: u32 = 0x0CE6;
const NATIVE_HID_VERSION: u32 = 0x0111;
const NATIVE_COUNTRY: u32 = 0;
const NATIVE_NAME: &[u8] = b"Sony Interactive Entertainment DualSense Wireless Controller";

type Writev = unsafe extern "C" fn(libc::c_int, *const libc::iovec, libc::c_int) -> libc::ssize_t;

fn real_writev() -> Writev {
    static REAL: OnceLock<usize> = OnceLock::new();
    let address = *REAL.get_or_init(|| unsafe {
        let name = c"writev";
        libc::dlsym(libc::RTLD_NEXT, name.as_ptr()) as usize
    });
    // If the symbol could not be resolved there is nothing sensible to do but
    // crash loudly here rather than silently drop the daemon's writes.
    assert!(address != 0, "ds5bridge-bluez-hook: cannot resolve writev");
    unsafe { std::mem::transmute::<usize, Writev>(address) }
}

fn debug_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("DS5_HOOK_DEBUG").is_some())
}

fn runtime_dir() -> Option<&'static std::path::Path> {
    static DIR: OnceLock<Option<std::path::PathBuf>> = OnceLock::new();
    DIR.get_or_init(|| {
        let path = PathBuf::from(std::env::var_os("DS5BRIDGE_RUNTIME_DIR")?);
        if !path.is_absolute() {
            return None;
        }
        Some(path)
    })
    .as_deref()
}

fn nul_terminated(buffer: &[u8]) -> Option<&str> {
    let end = buffer
        .iter()
        .position(|byte| *byte == 0)
        .unwrap_or(buffer.len());
    std::str::from_utf8(&buffer[..end]).ok()
}

macro_rules! note {
    ($($arg:tt)*) => {
        if debug_enabled() {
            eprintln!("[ds5-hook] {}", format!($($arg)*));
        }
    };
}

/// Is this buffer a `UHID_CREATE2` for the controller we care about?
fn is_our_create2(buffer: &[u8]) -> bool {
    if buffer.len() < MIN_CREATE2_LEN {
        return false;
    }
    if u32::from_ne_bytes(buffer[0..4].try_into().unwrap()) != UHID_CREATE2 {
        return false;
    }
    let vendor = u32::from_ne_bytes(buffer[OFF_VENDOR..OFF_VENDOR + 4].try_into().unwrap());
    let product = u32::from_ne_bytes(buffer[OFF_PRODUCT..OFF_PRODUCT + 4].try_into().unwrap());
    vendor == SONY && product == DUALSENSE
}

/// What should happen to one Bluetooth input report.
#[derive(Debug, PartialEq, Eq)]
enum InputAction {
    Wired(usize),
    Microphone([u8; MIC_OPUS_FRAME_LEN]),
    Drop,
    Pass,
}

/// Turn a Bluetooth input report into the wired one the driver now expects.
///
/// State reports are rewritten in place. Microphone reports cannot be
/// described by the native USB descriptor, so their Opus frame is returned to
/// the caller for the runtime side channel and the UHID event is suppressed.
///
/// Three cases, and the third is the interesting one:
///
/// * a state report — `0x31`, sequence, then the 63-byte payload — becomes
///   `0x01` and the same payload, because the payload is identical between
///   transports and only the header differs;
/// * a **microphone** frame is copied to the private runtime side channel;
///   feeding Bluetooth report `0x31` into a native USB descriptor makes the
///   HID layer discard it before hidraw can see it;
/// * anything else passes through, because guessing is how this project has
///   broken things before.
fn translate_input(event: &mut [u8]) -> InputAction {
    let Some(size_bytes) = event.get(OFF_INPUT_SIZE..OFF_INPUT_SIZE + 2) else {
        return InputAction::Pass;
    };
    let size = u16::from_ne_bytes(size_bytes.try_into().unwrap()) as usize;
    let Some(data) = event.get(OFF_INPUT_DATA..OFF_INPUT_DATA + size) else {
        return InputAction::Pass;
    };

    // Some stacks prefix the HIDP transaction byte; accept both framings for
    // the same reason the parser does.
    let body = match data.first().copied() {
        Some(BT_HIDP_INPUT_PREFIX) if data.get(1) == Some(&BT_INPUT_REPORT_ID) => &data[1..],
        Some(BT_INPUT_REPORT_ID) => data,
        _ => return InputAction::Pass,
    };
    let Some(sequence) = body.get(1).copied() else {
        return InputAction::Pass;
    };
    if sequence & MIC_AUDIO_FLAG != 0 {
        return mic_frame(body.get(2..).unwrap_or_default())
            .copied()
            .map(InputAction::Microphone)
            .unwrap_or(InputAction::Drop);
    }
    let Some(payload) = body
        .get(2..2 + INPUT_PAYLOAD_LEN)
        .and_then(|payload| payload.try_into().ok())
    else {
        return InputAction::Pass;
    };

    let mut wired = [0u8; WIRED_INPUT_REPORT_LEN];
    write_wired(payload, &mut wired);

    event[OFF_INPUT_SIZE..OFF_INPUT_SIZE + 2]
        .copy_from_slice(&(WIRED_INPUT_REPORT_LEN as u16).to_ne_bytes());
    event[OFF_INPUT_DATA..OFF_INPUT_DATA + WIRED_INPUT_REPORT_LEN].copy_from_slice(&wired);
    InputAction::Wired(OFF_INPUT_DATA + WIRED_INPUT_REPORT_LEN)
}

fn microphone_socket() -> Option<&'static UnixDatagram> {
    static SOCKET: OnceLock<Option<UnixDatagram>> = OnceLock::new();
    SOCKET
        .get_or_init(|| {
            let socket = UnixDatagram::unbound().ok()?;
            socket.set_nonblocking(true).ok()?;
            Some(socket)
        })
        .as_ref()
}

fn forward_microphone(fd: libc::c_int, frame: &[u8; MIC_OPUS_FRAME_LEN]) {
    static FORWARDED: AtomicU64 = AtomicU64::new(0);
    static MISSED: AtomicU64 = AtomicU64::new(0);

    let sent = devices()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .by_fd
        .get(&fd)
        .and_then(|outgoing| outgoing.microphone_path.as_deref())
        .and_then(|path| microphone_socket()?.send_to(frame, path).ok())
        == Some(frame.len());
    let counter = if sent { &FORWARDED } else { &MISSED };
    let n = counter.fetch_add(1, Ordering::Relaxed) + 1;
    if n == 1 || n % 5_000 == 0 {
        if sent {
            note!("forwarded {n} microphone frames");
        } else {
            note!("microphone side channel unavailable for {n} frames");
        }
    }
}

fn feature_crc(body: &[u8]) -> u32 {
    let seeded = crc::update(u32::MAX, &[FEATURE_CRC_SEED]);
    !crc::update(seeded, body)
}

/// Preserve the controller's feature data while changing its transport form.
///
/// Bluetooth feature replies that correspond exactly to a report in the
/// native USB descriptor use their final four bytes for a CRC seeded with
/// 0xA3; native USB returns zeroes there. The body is controller-specific, so
/// validate the id, declared length and CRC before changing only that trailer.
/// Anything unfamiliar passes through untouched.
fn translate_feature_reply(event: &mut [u8]) -> bool {
    if event.len() < OFF_GET_REPORT_DATA {
        return false;
    }
    let error = u16::from_ne_bytes(
        event[OFF_GET_REPORT_ERROR..OFF_GET_REPORT_ERROR + 2]
            .try_into()
            .unwrap(),
    );
    if error != 0 {
        return false;
    }
    let size = u16::from_ne_bytes(
        event[OFF_GET_REPORT_SIZE..OFF_GET_REPORT_SIZE + 2]
            .try_into()
            .unwrap(),
    ) as usize;
    let Some(report) = event.get_mut(OFF_GET_REPORT_DATA..OFF_GET_REPORT_DATA + size) else {
        return false;
    };
    let Some(expected_len) = report
        .first()
        .copied()
        .and_then(ds5bridge_core::usb::native_feature_length)
    else {
        return false;
    };
    if size != expected_len || size <= 4 {
        return false;
    }

    let crc_at = size - 4;
    let expected = u32::from_le_bytes(report[crc_at..].try_into().unwrap());
    if feature_crc(&report[..crc_at]) != expected {
        return false;
    }
    report[crc_at..].fill(0);
    true
}

/// Everything leaving for the controller passes through one hand.
///
/// Two producers write output reports: `hid-playstation`, which now speaks the
/// wired protocol and sends `0x02`, and this project's daemon, which writes
/// Bluetooth reports (`0x31`, `0x32`, `0x39`) straight through `hidraw`. Both
/// arrive here as `UHID_OUTPUT` events on their way to the radio.
///
/// They share a 4-bit sequence nibble, and two writers incrementing it
/// independently is a silent fault: the controller reads a gap as a lost
/// report. So this is the single authority — it stamps the sequence on every
/// outgoing report and reseals the CRC, and neither producer has to know.
struct Outgoing {
    /// The persistent set-state block, which is a level rather than a message.
    state: [u8; SET_STATE_BLOCK_LEN],
    sequence: u8,
    microphone_path: Option<PathBuf>,
}

impl Outgoing {
    fn new(microphone_path: Option<PathBuf>) -> Self {
        Self {
            state: output::DEFAULT_SET_STATE,
            sequence: 0,
            microphone_path,
        }
    }

    fn stamp(&mut self, report: &mut [u8]) {
        report[1] = (self.sequence & 0x0F) << 4;
        self.sequence = self.sequence.wrapping_add(1);
        crc::seal(report);
    }

    fn adopt_set_state(&mut self, report: &[u8]) -> bool {
        if report.len() != SET_STATE_LEN || report.get(2) != Some(&(output::Block::SetState as u8))
        {
            return false;
        }
        self.state
            .copy_from_slice(&report[3..3 + SET_STATE_BLOCK_LEN]);
        true
    }
}

#[derive(Default)]
struct Devices {
    by_fd: HashMap<libc::c_int, Outgoing>,
}

impl Devices {
    fn register(&mut self, fd: libc::c_int, microphone_path: Option<PathBuf>) {
        self.by_fd.insert(fd, Outgoing::new(microphone_path));
    }

    fn unregister(&mut self, fd: libc::c_int) {
        self.by_fd.remove(&fd);
    }

    fn contains(&self, fd: libc::c_int) -> bool {
        self.by_fd.contains_key(&fd)
    }

    fn outgoing_mut(&mut self, fd: libc::c_int) -> Option<&mut Outgoing> {
        self.by_fd.get_mut(&fd)
    }
}

fn devices() -> &'static Mutex<Devices> {
    static DEVICES: OnceLock<Mutex<Devices>> = OnceLock::new();
    DEVICES.get_or_init(|| Mutex::new(Devices::default()))
}

fn register(fd: libc::c_int, microphone_path: Option<PathBuf>) {
    devices()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .register(fd, microphone_path);
}

fn unregister(fd: libc::c_int) {
    devices()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .unregister(fd);
}

fn translating(fd: libc::c_int) -> bool {
    devices()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .contains(fd)
}

/// Turn what the driver sends into what the controller understands.
///
/// Returns the new report length, or `None` to leave the event alone.
/// Returned when the event should not reach the controller at all.
const DROPPED: usize = usize::MAX;

fn translate_output(event: &mut [u8], outgoing: &mut Outgoing) -> Option<usize> {
    let size = u16::from_ne_bytes(
        event[OFF_OUTPUT_SIZE..OFF_OUTPUT_SIZE + 2]
            .try_into()
            .ok()?,
    ) as usize;
    if size == 0 || size > UHID_DATA_MAX {
        return None;
    }
    let data = event.get(OFF_OUTPUT_DATA..OFF_OUTPUT_DATA + size)?;
    let id = *data.first()?;

    match id {
        // The driver's wired set-state. Merge it into the level we keep and
        // send the Bluetooth form; the merge decides which fields the driver
        // is actually allowed to set.
        WIRED_OUTPUT_ID => {
            if size != WIRED_OUTPUT_LEN {
                return Some(DROPPED);
            }
            let changed = output::merge_wired_output(&mut outgoing.state, &data[1..]);
            if !changed {
                // Nothing moved, so there is nothing worth an airtime slot.
                // Sending it anyway is how 53 identical reports a second ended
                // up on the wire earlier in this project. Returning `None`
                // here would be worse than useless: it means "leave the event
                // alone", and the event is a raw `0x02` the controller does
                // not understand. Measured, exactly that leaked onto the air.
                return Some(DROPPED);
            }
            let mut report = [0u8; SET_STATE_LEN];
            let state = outgoing.state;
            output::build_set_state(&state, 0, &mut report);
            outgoing.stamp(&mut report);
            event[OFF_OUTPUT_DATA..OFF_OUTPUT_DATA + SET_STATE_LEN].copy_from_slice(&report);
            event[OFF_OUTPUT_SIZE..OFF_OUTPUT_SIZE + 2]
                .copy_from_slice(&(SET_STATE_LEN as u16).to_ne_bytes());
            count_output();
            Some(SET_STATE_LEN)
        }
        // A complete set-state report from the daemon is the newest level for
        // every field. Adopt it before stamping so a later partial report from
        // hid-playstation merges onto this state rather than an old default.
        SET_STATE_ID => {
            if !outgoing.adopt_set_state(data) {
                return Some(DROPPED);
            }
            let report = event.get_mut(OFF_OUTPUT_DATA..OFF_OUTPUT_DATA + size)?;
            outgoing.stamp(report);
            Some(size)
        }
        // Audio reports carry no persistent set-state block. Their exact
        // lengths are part of the private Bluetooth protocol; rejecting a
        // malformed known id keeps this preload hook from ever indexing or
        // sealing an undersized report inside bluetoothd.
        AUDIO_STATUS_ID if size == AUDIO_STATUS_LEN => {
            let report = event.get_mut(OFF_OUTPUT_DATA..OFF_OUTPUT_DATA + size)?;
            outgoing.stamp(report);
            Some(size)
        }
        AUDIO_RT_ID if size == AUDIO_RT_LEN => {
            let report = event.get_mut(OFF_OUTPUT_DATA..OFF_OUTPUT_DATA + size)?;
            outgoing.stamp(report);
            Some(size)
        }
        AUDIO_STATUS_ID | AUDIO_RT_ID => Some(DROPPED),
        // Anything else the driver invents is not something the controller
        // speaks over this transport, so it does not go out.
        _ => Some(DROPPED),
    }
}

static OUTPUTS: AtomicU64 = AtomicU64::new(0);

fn count_output() {
    let n = OUTPUTS.fetch_add(1, Ordering::Relaxed);
    if n == 0 || n % 200 == 0 {
        note!("translated {} output reports", n + 1);
    }
}

/// Rewrite the event in place: declare the native USB identity and descriptor.
///
/// Returns false if the buffer cannot hold the descriptor, in which case the
/// caller passes the original through untouched.
fn rewrite(buffer: &mut [u8]) -> bool {
    let wanted = OFF_RD_DATA + WIRED_REPORT_DESCRIPTOR.len();
    if buffer.len() < wanted {
        note!(
            "event is {} bytes, the wired descriptor needs {wanted}; passing through",
            buffer.len()
        );
        return false;
    }
    let was_bus = u16::from_ne_bytes(buffer[OFF_BUS..OFF_BUS + 2].try_into().unwrap());
    let was_size = u16::from_ne_bytes(buffer[OFF_RD_SIZE..OFF_RD_SIZE + 2].try_into().unwrap());

    buffer[OFF_NAME..OFF_NAME + NAME_LEN].fill(0);
    buffer[OFF_NAME..OFF_NAME + NATIVE_NAME.len()].copy_from_slice(NATIVE_NAME);
    buffer[OFF_BUS..OFF_BUS + 2].copy_from_slice(&BUS_USB.to_ne_bytes());
    buffer[OFF_VERSION..OFF_VERSION + 4].copy_from_slice(&NATIVE_HID_VERSION.to_ne_bytes());
    buffer[OFF_COUNTRY..OFF_COUNTRY + 4].copy_from_slice(&NATIVE_COUNTRY.to_ne_bytes());
    buffer[OFF_RD_SIZE..OFF_RD_SIZE + 2]
        .copy_from_slice(&(WIRED_REPORT_DESCRIPTOR.len() as u16).to_ne_bytes());
    buffer[OFF_RD_DATA..OFF_RD_DATA + WIRED_REPORT_DESCRIPTOR.len()]
        .copy_from_slice(&WIRED_REPORT_DESCRIPTOR);

    note!(
        "DualSense: bus {was_bus} -> {BUS_USB}, descriptor {was_size} -> {} bytes",
        WIRED_REPORT_DESCRIPTOR.len()
    );
    true
}

type Read = unsafe extern "C" fn(libc::c_int, *mut libc::c_void, libc::size_t) -> libc::ssize_t;

fn real_read() -> Read {
    static REAL: OnceLock<usize> = OnceLock::new();
    let address = *REAL.get_or_init(|| unsafe {
        let name = c"read";
        libc::dlsym(libc::RTLD_NEXT, name.as_ptr()) as usize
    });
    assert!(address != 0, "ds5bridge-bluez-hook: cannot resolve read");
    unsafe { std::mem::transmute::<usize, Read>(address) }
}

/// # Safety
///
/// Called by the dynamic linker in place of libc's `read`, with the same
/// contract. The buffer is only touched when it holds a `UHID_OUTPUT` event
/// for the device we rewrote, and the returned length is always the one the
/// real call produced — the event struct is fixed-size, so translating within
/// it changes no length the caller can observe.
#[no_mangle]
pub unsafe extern "C" fn read(
    fd: libc::c_int,
    buf: *mut libc::c_void,
    count: libc::size_t,
) -> libc::ssize_t {
    let ret = real_read()(fd, buf, count);
    if ret < 4 || buf.is_null() || !translating(fd) {
        return ret;
    }
    let event = std::slice::from_raw_parts_mut(buf as *mut u8, ret as usize);
    if u32::from_ne_bytes(event[0..4].try_into().unwrap()) != UHID_OUTPUT {
        return ret;
    }
    if event.len() < OFF_OUTPUT_SIZE + 2 {
        return ret;
    }
    let dropped = devices()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .outgoing_mut(fd)
        .and_then(|outgoing| translate_output(event, outgoing))
        == Some(DROPPED);
    if dropped {
        event[0..4].copy_from_slice(&UHID_STOP.to_ne_bytes());
    }
    ret
}

/// # Safety
///
/// Called by the dynamic linker in place of libc's `writev`, with the same
/// contract. Every argument is passed through untouched unless the buffer is
/// recognised, and the recognised case copies before modifying.
#[no_mangle]
pub unsafe extern "C" fn writev(
    fd: libc::c_int,
    iov: *const libc::iovec,
    iovcnt: libc::c_int,
) -> libc::ssize_t {
    let real = real_writev();

    // Fast path first: a uhid event is written as a single buffer, so anything
    // scattered or empty cannot be one.
    if iovcnt != 1 || iov.is_null() {
        return real(fd, iov, iovcnt);
    }
    let entry = &*iov;
    if entry.iov_base.is_null() || entry.iov_len < MIN_CREATE2_LEN {
        return real(fd, iov, iovcnt);
    }

    let buffer = std::slice::from_raw_parts(entry.iov_base as *const u8, entry.iov_len);
    let kind = u32::from_ne_bytes(buffer[0..4].try_into().unwrap());

    match kind {
        UHID_CREATE2 if is_our_create2(buffer) => {
            let microphone_path = buffer
                .get(OFF_UNIQ..OFF_UNIQ + UNIQ_LEN)
                .and_then(nul_terminated)
                .and_then(|uniq| runtime_dir().and_then(|dir| microphone_socket_path(dir, uniq)));
            // Copy before touching: the caller owns that memory and may reuse it.
            let mut patched = buffer.to_vec();
            if !rewrite(&mut patched) {
                return real(fd, iov, iovcnt);
            }
            let replacement = libc::iovec {
                iov_base: patched.as_mut_ptr() as *mut libc::c_void,
                iov_len: patched.len(),
            };
            let sent = real(fd, &replacement, 1);
            if sent == replacement.iov_len as libc::ssize_t {
                register(fd, microphone_path);
                note!("tracking DualSense uhid fd {fd}");
            }
            sent
        }
        UHID_INPUT2 if translating(fd) => {
            let mut patched = buffer.to_vec();
            match translate_input(&mut patched) {
                InputAction::Wired(len) => {
                    count_translated();
                    let replacement = libc::iovec {
                        iov_base: patched.as_mut_ptr() as *mut libc::c_void,
                        iov_len: len,
                    };
                    // The report shrank; report the caller's length back so a
                    // short return is not mistaken for a partial write.
                    let sent = real(fd, &replacement, 1);
                    if sent == len as libc::ssize_t {
                        entry.iov_len as libc::ssize_t
                    } else {
                        sent
                    }
                }
                InputAction::Microphone(frame) => {
                    forward_microphone(fd, &frame);
                    entry.iov_len as libc::ssize_t
                }
                InputAction::Drop => entry.iov_len as libc::ssize_t,
                InputAction::Pass => real(fd, iov, iovcnt),
            }
        }
        UHID_GET_REPORT_REPLY if translating(fd) => {
            let mut patched = buffer.to_vec();
            if !translate_feature_reply(&mut patched) {
                return real(fd, iov, iovcnt);
            }
            let replacement = libc::iovec {
                iov_base: patched.as_mut_ptr() as *mut libc::c_void,
                iov_len: patched.len(),
            };
            note!(
                "translated feature report 0x{:02X} to USB form",
                patched[OFF_GET_REPORT_DATA]
            );
            real(fd, &replacement, 1)
        }
        UHID_DESTROY if translating(fd) => {
            let sent = real(fd, iov, iovcnt);
            if sent >= 0 {
                unregister(fd);
                note!("stopped tracking DualSense uhid fd {fd}");
            }
            sent
        }
        _ => real(fd, iov, iovcnt),
    }
}

type Close = unsafe extern "C" fn(libc::c_int) -> libc::c_int;

fn real_close() -> Close {
    static REAL: OnceLock<usize> = OnceLock::new();
    let address = *REAL.get_or_init(|| unsafe {
        let name = c"close";
        libc::dlsym(libc::RTLD_NEXT, name.as_ptr()) as usize
    });
    assert!(address != 0, "ds5bridge-bluez-hook: cannot resolve close");
    unsafe { std::mem::transmute::<usize, Close>(address) }
}

/// Forget a rewritten device before its descriptor can be reused for an
/// unrelated file. Every untracked descriptor still goes straight through.
///
/// # Safety
///
/// Called by the dynamic linker in place of libc's `close`, with the same
/// contract. The hook only removes bookkeeping keyed by the numeric file
/// descriptor before forwarding the call unchanged.
#[no_mangle]
pub unsafe extern "C" fn close(fd: libc::c_int) -> libc::c_int {
    if translating(fd) {
        unregister(fd);
        note!("closed DualSense uhid fd {fd}");
    }
    real_close()(fd)
}

static TRANSLATED: AtomicU64 = AtomicU64::new(0);

fn count_translated() {
    let n = TRANSLATED.fetch_add(1, Ordering::Relaxed);
    if n == 0 || n % 5_000 == 0 {
        note!("translated {} input reports", n + 1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn decode(hex: &str) -> Vec<u8> {
        assert_eq!(hex.len() % 2, 0);
        hex.as_bytes()
            .chunks_exact(2)
            .map(|pair| {
                let text = std::str::from_utf8(pair).unwrap();
                u8::from_str_radix(text, 16).unwrap()
            })
            .collect()
    }

    fn reply(report: &[u8]) -> Vec<u8> {
        let mut event = vec![0u8; OFF_GET_REPORT_DATA + report.len()];
        event[0..4].copy_from_slice(&UHID_GET_REPORT_REPLY.to_ne_bytes());
        event[OFF_GET_REPORT_SIZE..OFF_GET_REPORT_SIZE + 2]
            .copy_from_slice(&(report.len() as u16).to_ne_bytes());
        event[OFF_GET_REPORT_DATA..].copy_from_slice(report);
        event
    }

    fn input_event(report: &[u8]) -> Vec<u8> {
        let mut event = vec![0u8; OFF_INPUT_DATA + report.len()];
        event[0..4].copy_from_slice(&UHID_INPUT2.to_ne_bytes());
        event[OFF_INPUT_SIZE..OFF_INPUT_SIZE + 2]
            .copy_from_slice(&(report.len() as u16).to_ne_bytes());
        event[OFF_INPUT_DATA..].copy_from_slice(report);
        event
    }

    fn output_event(report: &[u8]) -> Vec<u8> {
        let mut event = vec![0u8; OFF_OUTPUT_SIZE + 2];
        event[0..4].copy_from_slice(&UHID_OUTPUT.to_ne_bytes());
        event[OFF_OUTPUT_SIZE..OFF_OUTPUT_SIZE + 2]
            .copy_from_slice(&(report.len() as u16).to_ne_bytes());
        event[OFF_OUTPUT_DATA..OFF_OUTPUT_DATA + report.len()].copy_from_slice(report);
        event
    }

    #[test]
    fn microphone_input_is_extracted_instead_of_entering_usb_hid() {
        let mut report = vec![0u8; 2 + 1 + MIC_OPUS_FRAME_LEN];
        report[0] = BT_INPUT_REPORT_ID;
        report[1] = MIC_AUDIO_FLAG;
        report[2] = 0xA5;
        for (index, byte) in report[3..].iter_mut().enumerate() {
            *byte = index as u8;
        }
        let mut event = input_event(&report);
        match translate_input(&mut event) {
            InputAction::Microphone(frame) => {
                assert_eq!(frame[0], 0);
                assert_eq!(
                    frame[MIC_OPUS_FRAME_LEN - 1],
                    (MIC_OPUS_FRAME_LEN - 1) as u8
                );
            }
            action => panic!("unexpected input action: {action:?}"),
        }
    }

    #[test]
    fn create2_is_rewritten_to_the_native_usb_hid_identity() {
        let mut event = vec![0u8; OFF_RD_DATA + 321];
        let bluetooth_name = b"DualSense Wireless Controller";
        event[0..4].copy_from_slice(&UHID_CREATE2.to_ne_bytes());
        event[OFF_NAME..OFF_NAME + bluetooth_name.len()].copy_from_slice(bluetooth_name);
        event[OFF_RD_SIZE..OFF_RD_SIZE + 2].copy_from_slice(&321u16.to_ne_bytes());
        event[OFF_BUS..OFF_BUS + 2].copy_from_slice(&5u16.to_ne_bytes());
        event[OFF_VENDOR..OFF_VENDOR + 4].copy_from_slice(&SONY.to_ne_bytes());
        event[OFF_PRODUCT..OFF_PRODUCT + 4].copy_from_slice(&DUALSENSE.to_ne_bytes());
        event[OFF_VERSION..OFF_VERSION + 4].copy_from_slice(&0x0100u32.to_ne_bytes());
        event[OFF_COUNTRY..OFF_COUNTRY + 4].copy_from_slice(&33u32.to_ne_bytes());

        assert!(rewrite(&mut event));
        assert_eq!(&event[OFF_NAME..OFF_NAME + NATIVE_NAME.len()], NATIVE_NAME);
        assert_eq!(event[OFF_NAME + NATIVE_NAME.len()], 0);
        assert_eq!(
            u16::from_ne_bytes(event[OFF_BUS..OFF_BUS + 2].try_into().unwrap()),
            BUS_USB
        );
        assert_eq!(
            u32::from_ne_bytes(event[OFF_VERSION..OFF_VERSION + 4].try_into().unwrap()),
            NATIVE_HID_VERSION
        );
        assert_eq!(
            u32::from_ne_bytes(event[OFF_COUNTRY..OFF_COUNTRY + 4].try_into().unwrap()),
            NATIVE_COUNTRY
        );
        assert_eq!(
            u16::from_ne_bytes(event[OFF_RD_SIZE..OFF_RD_SIZE + 2].try_into().unwrap()) as usize,
            WIRED_REPORT_DESCRIPTOR.len()
        );
        assert_eq!(
            &event[OFF_RD_DATA..OFF_RD_DATA + WIRED_REPORT_DESCRIPTOR.len()],
            &WIRED_REPORT_DESCRIPTOR
        );
    }

    #[test]
    fn hardware_features_keep_the_controller_data_but_take_usb_framing() {
        let reports = [
            "05f6ff00000b0074227ddd922270dda1227bdd1c021c020320e5df9f1f8bdf062000e00900de8481ab",
            "0997624cef667c0825009661f28c4cec200c4732",
            "204a756c202034203230323531303a31303a333202000400140400002a001001510a00000000000000000000300600002a0001000a000200060000008c79e3d5",
        ];

        for encoded in reports {
            let bluetooth = decode(encoded);
            let mut event = reply(&bluetooth);
            assert!(translate_feature_reply(&mut event));
            let usb = &event[OFF_GET_REPORT_DATA..];
            assert_eq!(&usb[..usb.len() - 4], &bluetooth[..bluetooth.len() - 4]);
            assert_eq!(&usb[usb.len() - 4..], &[0, 0, 0, 0]);
        }

        let firmware = decode(reports[2]);
        let mut event = reply(&firmware);
        assert!(translate_feature_reply(&mut event));
        let usb = &event[OFF_GET_REPORT_DATA..];
        assert_eq!(
            u32::from_le_bytes(usb[24..28].try_into().unwrap()),
            0x0000_0414
        );
        assert_eq!(
            u32::from_le_bytes(usb[28..32].try_into().unwrap()),
            0x0110_002A
        );
        assert_eq!(u16::from_le_bytes(usb[44..46].try_into().unwrap()), 0x0630);
    }

    fn bluetooth_feature(id: u8, len: usize) -> Vec<u8> {
        assert!(len > 4);
        let mut report: Vec<u8> = (0..len)
            .map(|index| id.wrapping_add((index as u8).wrapping_mul(17)))
            .collect();
        report[0] = id;
        let crc_at = len - 4;
        let checksum = feature_crc(&report[..crc_at]);
        report[crc_at..].copy_from_slice(&checksum.to_le_bytes());
        report
    }

    #[test]
    fn every_crc_bearing_native_feature_can_take_usb_framing() {
        let reports = [
            (0x05, 41),
            (0x08, 48),
            (0x09, 20),
            (0x0A, 27),
            (0x0B, 42),
            (0x0C, 42),
            (0x20, 64),
            (0x21, 5),
            (0x22, 64),
            (0x80, 64),
            (0x81, 64),
            (0x82, 10),
            (0x83, 64),
            (0x84, 64),
            (0xE0, 64),
            (0xF0, 64),
            (0xF1, 64),
            (0xF2, 16),
            (0xF4, 64),
        ];

        for (id, len) in reports {
            let bluetooth = bluetooth_feature(id, len);
            let mut event = reply(&bluetooth);
            assert!(translate_feature_reply(&mut event), "report 0x{id:02X}");
            let usb = &event[OFF_GET_REPORT_DATA..];
            assert_eq!(&usb[..len - 4], &bluetooth[..len - 4]);
            assert_eq!(&usb[len - 4..], &[0, 0, 0, 0]);
        }
    }

    #[test]
    fn captured_extended_features_have_bluetooth_crc_trailers() {
        let reports = [
            "0b97624cef667c082500015a002bcf0eb4009661f28c4cec00000000000000000000000000001af53199",
            "220200140400002a00100100000000000097624cef667c0a0002000600000019000000a60a11aa0100080000006645d09425b5a24a2a000100000000a0ea9d23",
            "810000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000ee7ac678",
            "83ffffffff00000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000eef32a0f",
            "f1ffffffff0000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000010d81700",
            "f2000010ff00000000000000b2709783",
        ];

        for encoded in reports {
            let bluetooth = decode(encoded);
            let crc_at = bluetooth.len() - 4;
            assert_eq!(
                feature_crc(&bluetooth[..crc_at]),
                u32::from_le_bytes(bluetooth[crc_at..].try_into().unwrap()),
                "report 0x{:02X}",
                bluetooth[0]
            );

            let mut event = reply(&bluetooth);
            assert!(translate_feature_reply(&mut event));
            let usb = &event[OFF_GET_REPORT_DATA..];
            assert_eq!(&usb[..crc_at], &bluetooth[..crc_at]);
            assert_eq!(&usb[crc_at..], &[0, 0, 0, 0]);
        }
    }

    #[test]
    fn feature_translation_rejects_unknown_ids_lengths_and_usb_trailers() {
        let unknown = bluetooth_feature(0x7F, 64);
        let mut event = reply(&unknown);
        let before = event.clone();
        assert!(!translate_feature_reply(&mut event));
        assert_eq!(event, before);

        let wrong_length = bluetooth_feature(0x22, 63);
        let mut event = reply(&wrong_length);
        let before = event.clone();
        assert!(!translate_feature_reply(&mut event));
        assert_eq!(event, before);

        let mut usb = bluetooth_feature(0x81, 64);
        usb[60..].fill(0);
        assert_ne!(feature_crc(&usb[..60]), 0);
        let mut event = reply(&usb);
        let before = event.clone();
        assert!(!translate_feature_reply(&mut event));
        assert_eq!(event, before);

        for short in [[0x85, 0, 0].as_slice(), [0xF5, 0, 0, 0].as_slice()] {
            let mut event = reply(short);
            let before = event.clone();
            assert!(!translate_feature_reply(&mut event));
            assert_eq!(event, before);
        }
    }

    #[test]
    fn an_invalid_feature_crc_is_left_untouched() {
        let mut report = decode(
            "204a756c202034203230323531303a31303a333202000400140400002a001001510a00000000000000000000300600002a0001000a000200060000008c79e3d5",
        );
        report[24] ^= 1;
        let mut event = reply(&report);
        let before = event.clone();
        assert!(!translate_feature_reply(&mut event));
        assert_eq!(event, before);
    }

    #[test]
    fn output_sequence_and_state_are_scoped_per_uhid_fd() {
        let mut devices = Devices::default();
        devices.register(10, None);
        devices.register(11, None);

        let mut first_a = [0u8; SET_STATE_LEN];
        first_a[0] = SET_STATE_ID;
        devices.outgoing_mut(10).unwrap().stamp(&mut first_a);

        let mut first_b = [0u8; SET_STATE_LEN];
        first_b[0] = SET_STATE_ID;
        devices.outgoing_mut(11).unwrap().stamp(&mut first_b);

        let mut second_a = [0u8; SET_STATE_LEN];
        second_a[0] = SET_STATE_ID;
        devices.outgoing_mut(10).unwrap().stamp(&mut second_a);

        assert_eq!(first_a[1], 0x00);
        assert_eq!(first_b[1], 0x00);
        assert_eq!(second_a[1], 0x10);

        devices.unregister(10);
        assert!(!devices.contains(10));
        assert!(devices.contains(11));
    }

    #[test]
    fn malformed_known_output_lengths_are_dropped_without_sealing() {
        let mut outgoing = Outgoing::new(None);
        for id in [SET_STATE_ID, AUDIO_STATUS_ID, AUDIO_RT_ID] {
            let mut event = output_event(&[id]);
            assert_eq!(
                translate_output(&mut event, &mut outgoing),
                Some(DROPPED),
                "report 0x{id:02x}"
            );
        }
    }

    #[test]
    fn daemon_set_state_becomes_the_base_for_later_driver_merges() {
        let mut outgoing = Outgoing::new(None);
        let mut state = output::DEFAULT_SET_STATE;
        // RGB occupies bytes 44..47 of the persistent set-state block.
        state[44..47].copy_from_slice(&[0x5a, 0x6b, 0x7c]);
        let mut daemon = [0u8; SET_STATE_LEN];
        output::build_set_state(&state, 0, &mut daemon);
        let mut event = output_event(&daemon);

        assert_eq!(
            translate_output(&mut event, &mut outgoing),
            Some(SET_STATE_LEN)
        );
        assert_eq!(outgoing.state, state);

        let mut wired = [0u8; WIRED_OUTPUT_LEN];
        wired[0] = WIRED_OUTPUT_ID;
        wired[1 + output::FLAGS0] =
            output::ENABLE_RUMBLE_EMULATION | output::USE_RUMBLE_NOT_HAPTICS;
        wired[1 + output::RUMBLE_RIGHT] = 0x22;
        wired[1 + output::RUMBLE_LEFT] = 0x33;
        let mut event = output_event(&wired);

        assert_eq!(
            translate_output(&mut event, &mut outgoing),
            Some(SET_STATE_LEN)
        );
        assert_eq!(&outgoing.state[44..47], &[0x5a, 0x6b, 0x7c]);
        assert_eq!(outgoing.state[output::RUMBLE_RIGHT], 0x22);
        assert_eq!(outgoing.state[output::RUMBLE_LEFT], 0x33);
    }
}
