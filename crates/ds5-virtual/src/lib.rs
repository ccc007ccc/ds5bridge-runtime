//! Publish a controller the system treats as a wired DualSense.
//!
//! `hid-playstation` chooses its wired or Bluetooth protocol from `hdev->bus`.
//! A uhid device declares its own bus, so creating one as `BUS_USB` with Sony's
//! vendor and product ids makes the kernel bind it as a cabled controller and
//! apply the wired report format. Games then see the format they expect,
//! whether or not Steam Input is involved.
//!
//! This is not a trick: uhid exists so userspace can publish HID devices, and
//! BlueZ already uses it for every Bluetooth HID device, including the very
//! controller this bridge takes over.

#![forbid(unsafe_code)]

pub mod descriptor;
pub mod uhid;

use std::collections::HashMap;
use std::fs::{File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::fd::AsRawFd;
use std::path::Path;
use std::time::Duration;

pub use descriptor::WIRED_REPORT_DESCRIPTOR;
pub use uhid::{DeviceInfo, Incoming};

const UHID_PATH: &str = "/dev/uhid";

/// Sony's identifiers, so the kernel and Steam recognise the device as the real
/// controller rather than a generic gamepad.
pub const VENDOR_SONY: u32 = 0x054C;
pub const PRODUCT_DUALSENSE: u32 = 0x0CE6;

/// Feature reports `hid-playstation` reads while probing a wired DualSense.
///
/// This is not a guess. Creating the device without answering report `0x09`
/// makes the driver log `Failed to get MAC address from DualSense` and then
/// `Failed to create dualsense`, so these have to be available before the
/// device is published, not after.
pub mod feature {
    /// Pairing info, where the driver reads the controller's MAC address.
    pub const PAIRING_INFO: u8 = 0x09;
    pub const PAIRING_INFO_LEN: usize = 20;
    /// Motion sensor calibration.
    pub const CALIBRATION: u8 = 0x05;
    pub const CALIBRATION_LEN: usize = 41;
    /// Firmware version.
    pub const FIRMWARE_INFO: u8 = 0x20;
    pub const FIRMWARE_INFO_LEN: usize = 64;

    /// Everything that must be cached before the virtual device is created,
    /// with the length the real controller returns for each.
    pub const REQUIRED: [(u8, usize); 3] = [
        (PAIRING_INFO, PAIRING_INFO_LEN),
        (FIRMWARE_INFO, FIRMWARE_INFO_LEN),
        (CALIBRATION, CALIBRATION_LEN),
    ];

    /// Where the controller's own address sits in the pairing-info report,
    /// little endian, which is where `hid-playstation` reads it from.
    pub const PAIRING_INFO_MAC: std::ops::Range<usize> = 1..7;

    /// Give the virtual device an address of its own, derived from the real
    /// controller's.
    ///
    /// `hid-playstation` keys its devices by MAC and refuses a second one with
    /// an address it has already seen:
    ///
    /// ```text
    /// Duplicate device found for MAC address a0:fa:9c:35:29:6f.
    /// probe with driver playstation failed with error -17
    /// ```
    ///
    /// The real controller keeps its registration, so the virtual one needs a
    /// distinct address. Flipping the locally-administered bit — XOR, not OR —
    /// stays stable for a given controller, so Steam's per-controller bindings
    /// survive reconnects, and it is guaranteed to differ from the real
    /// address even for a controller whose own address already has the bit
    /// set, where an OR would silently produce a duplicate and the kernel
    /// would refuse the device with -EEXIST.
    ///
    /// Must be applied exactly once per pairing block: applying it twice
    /// flips the bit back to the real address.
    pub fn derive_virtual_mac(pairing_info: &mut [u8]) {
        const LOCALLY_ADMINISTERED: u8 = 0x02;
        if let Some(most_significant) = pairing_info.get_mut(PAIRING_INFO_MAC.end - 1) {
            *most_significant ^= LOCALLY_ADMINISTERED;
        }
    }

    /// Format the address in a pairing-info report the way tools display it.
    pub fn read_mac(pairing_info: &[u8]) -> Option<String> {
        let mac = pairing_info.get(PAIRING_INFO_MAC)?;
        Some(format!(
            "{:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x}",
            mac[5], mac[4], mac[3], mac[2], mac[1], mac[0]
        ))
    }
}

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("cannot open {UHID_PATH}: {0}. The bridge needs root, or a udev rule granting access")]
    Open(io::Error),
    #[error("uhid write failed: {0}")]
    Write(io::Error),
    #[error("uhid read failed: {0}")]
    Read(io::Error),
    #[error("the kernel never started the device; no driver bound it")]
    NeverStarted,
    #[error("feature report 0x{0:02X} was not cached before the device was created")]
    MissingFeature(u8),
}

type Result<T> = std::result::Result<T, Error>;

/// A live virtual controller.
///
/// Dropping it destroys the device, so a panic cannot leave a phantom
/// controller in the user's list. Even if `Drop` does not run, the kernel
/// removes the device when the file descriptor closes, which is why owning this
/// is safer than owning the udev rule in the access module.
#[derive(Debug)]
pub struct VirtualController {
    fd: File,
    /// Reused across every send so the hot path never allocates.
    scratch: Box<[u8; uhid::EVENT_LEN]>,
    started: bool,
    /// Answers for the feature reports the driver reads during probe, taken
    /// from the real controller before this device existed.
    features: HashMap<u8, Vec<u8>>,
}

impl VirtualController {
    /// Create a wired-looking DualSense.
    ///
    /// `uniq` should identify the physical controller, normally its Bluetooth
    /// address. Steam keys per-controller configuration off it, so deriving it
    /// from the address keeps a user's bindings stable across reconnects and
    /// keeps two bridged controllers distinguishable.
    pub fn create(uniq: &str, features: HashMap<u8, Vec<u8>>) -> Result<Self> {
        Self::create_at(Path::new(UHID_PATH), uniq, features)
    }

    /// Same, against an explicit path, so tests can drive a pipe instead.
    pub fn create_at(path: &Path, uniq: &str, features: HashMap<u8, Vec<u8>>) -> Result<Self> {
        // Refuse early rather than let the driver fail obscurely during probe.
        for (id, _) in feature::REQUIRED {
            if !features.contains_key(&id) {
                return Err(Error::MissingFeature(id));
            }
        }

        let fd = OpenOptions::new()
            .read(true)
            .write(true)
            .open(path)
            .map_err(Error::Open)?;

        let info = DeviceInfo {
            name: "DualSense Wireless Controller".into(),
            phys: format!("ds5bridge/{uniq}"),
            uniq: uniq.to_owned(),
            bus: uhid::BUS_USB,
            vendor: VENDOR_SONY,
            product: PRODUCT_DUALSENSE,
            version: 0x0100,
            country: 0,
        };

        let mut controller = VirtualController {
            fd,
            scratch: Box::new([0u8; uhid::EVENT_LEN]),
            started: false,
            features,
        };

        uhid::create2(&info, &WIRED_REPORT_DESCRIPTOR, &mut controller.scratch);
        controller.write_scratch()?;
        Ok(controller)
    }

    fn write_scratch(&mut self) -> Result<()> {
        self.fd
            .write_all(self.scratch.as_slice())
            .map_err(Error::Write)
    }

    /// Push one wired input report to the kernel.
    ///
    /// On the hot path: one syscall, no allocation. The event buffer is owned
    /// by this struct and rewritten in place each time.
    pub fn send_input(&mut self, report: &[u8]) -> Result<()> {
        uhid::input2(report, &mut self.scratch);
        self.write_scratch()
    }

    /// Read one event from the kernel, waiting at most `timeout` for one.
    ///
    /// `Ok(None)` means no event arrived in time. That is the normal case by a
    /// wide margin — a bridged controller produces a handful of events a minute
    /// against hundreds of input reports a second — and it is what lets the
    /// servicing thread notice it has been asked to stop.
    ///
    /// Feature reads are answered here rather than being handed to the caller.
    /// The driver blocks waiting for the reply during probe, so anything that
    /// defers it risks the probe timing out, and there is nothing useful for a
    /// caller to decide: the answer is whatever the real controller said.
    pub fn read_event_within(&mut self, timeout: Duration) -> Result<Option<Incoming>> {
        if !ds5_hidraw::wait_readable(self.fd.as_raw_fd(), timeout).map_err(Error::Read)? {
            return Ok(None);
        }
        let mut buffer = vec![0u8; uhid::EVENT_LEN];
        let read = self.fd.read(&mut buffer).map_err(Error::Read)?;
        if read == 0 {
            // uhid does not produce empty reads; treating one as an event would
            // spin, so it is reported as the device having gone.
            return Err(Error::Read(io::Error::from(io::ErrorKind::UnexpectedEof)));
        }
        let event = uhid::parse(&buffer[..read]);

        match &event {
            Some(Incoming::Start) => self.started = true,
            Some(Incoming::GetReport { id, rnum, .. }) => {
                self.answer_get_report(*id, *rnum)?;
            }
            Some(Incoming::SetReport { id, .. }) => {
                // Nothing consumes host feature writes: hid-playstation never
                // sets one on the wired path, and forwarding them to the real
                // controller would need re-sealing with the feature CRC over a
                // different report size — machinery for a caller that does not
                // exist. Refusing with EIO is honest; the old reply of 0
                // claimed a write had happened when the bytes went nowhere.
                uhid::set_report_reply(*id, 5, &mut self.scratch);
                self.write_scratch()?;
            }
            _ => {}
        }
        Ok(event)
    }

    fn answer_get_report(&mut self, id: u32, rnum: u8) -> Result<()> {
        match self.features.get(&rnum) {
            Some(data) => {
                // The reply carries the report id first, the way the real
                // controller returns it over the wire.
                let mut payload = Vec::with_capacity(data.len());
                payload.extend_from_slice(data);
                uhid::get_report_reply(id, 0, &payload, &mut self.scratch);
            }
            // EIO, matching what the driver sees from a controller that cannot
            // answer, rather than inventing plausible data.
            None => uhid::get_report_reply(id, 5, &[], &mut self.scratch),
        }
        self.write_scratch()
    }

    /// Whether the kernel has told us a driver bound the device.
    ///
    /// Checked rather than assumed: a device that is created but never started
    /// looks fine from userspace and does nothing at all.
    pub fn is_started(&self) -> bool {
        self.started
    }

    /// The underlying descriptor, for a caller that wants to poll it alongside
    /// the controller's hidraw fd rather than blocking on each separately.
    pub fn raw_fd(&self) -> i32 {
        self.fd.as_raw_fd()
    }

    /// Split off a writer sharing the same descriptor.
    ///
    /// The uhid descriptor has to be read continuously while reports are being
    /// written to it, and both operations need `&mut`. Two blocking descriptors
    /// means two threads, so the writer gets its own handle and its own scratch
    /// buffer. Writes of a whole event are atomic to the kernel, so sharing the
    /// descriptor needs no lock between them.
    pub fn split_writer(&self) -> Result<VirtualWriter> {
        Ok(VirtualWriter {
            fd: self.fd.try_clone().map_err(Error::Open)?,
            scratch: Box::new([0u8; uhid::EVENT_LEN]),
        })
    }

    /// Destroy the device and report failure, unlike `Drop`.
    pub fn destroy(mut self) -> Result<()> {
        self.destroy_inner()
    }

    fn destroy_inner(&mut self) -> Result<()> {
        uhid::destroy(&mut self.scratch);
        self.write_scratch()
    }
}

impl Drop for VirtualController {
    fn drop(&mut self) {
        let _ = self.destroy_inner();
    }
}

/// The write half of a virtual controller.
///
/// Holds no lifetime tie to the controller: the kernel keeps the device alive
/// as long as any descriptor for it is open, and the controller's `Drop` is
/// what destroys it. A writer outliving its controller writes to a destroyed
/// device and gets an error, which is the correct outcome.
#[derive(Debug)]
pub struct VirtualWriter {
    fd: File,
    scratch: Box<[u8; uhid::EVENT_LEN]>,
}

impl VirtualWriter {
    /// Push one wired input report. One syscall, no allocation.
    pub fn send_input(&mut self, report: &[u8]) -> Result<()> {
        uhid::input2(report, &mut self.scratch);
        self.fd
            .write_all(self.scratch.as_slice())
            .map_err(Error::Write)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_descriptor_matches_native_usb() {
        assert_eq!(WIRED_REPORT_DESCRIPTOR.len(), 289);
        // Usage Page (Generic Desktop), Usage (Game Pad), Collection (Application)
        assert_eq!(
            &WIRED_REPORT_DESCRIPTOR[..6],
            &[0x05, 0x01, 0x09, 0x05, 0xA1, 0x01]
        );
        // Report ID (1): the wired input report the virtual device publishes.
        assert_eq!(&WIRED_REPORT_DESCRIPTOR[6..8], &[0x85, 0x01]);
        // Native USB ends after feature report F5. F6-F9 belong to Bluetooth.
        assert_eq!(
            &WIRED_REPORT_DESCRIPTOR[280..],
            &[0x85, 0xF5, 0x09, 0x36, 0x95, 0x03, 0xB1, 0x02, 0xC0]
        );
    }

    #[test]
    fn creating_without_the_required_features_is_refused_early() {
        // Better a clear error here than `Failed to create dualsense` in dmesg.
        let error = VirtualController::create_at(Path::new("/dev/null"), "test", HashMap::new())
            .expect_err("should fail");
        assert!(
            matches!(error, Error::MissingFeature(feature::PAIRING_INFO)),
            "got {error}"
        );
    }

    #[test]
    fn the_derived_mac_differs_from_the_real_one_but_is_stable() {
        // Bytes as the controller returns them: id, then the address little endian.
        let real = [0x09u8, 0x6f, 0x29, 0x35, 0x9c, 0xfa, 0xa0];
        assert_eq!(feature::read_mac(&real).unwrap(), "a0:fa:9c:35:29:6f");

        let mut derived = real;
        feature::derive_virtual_mac(&mut derived);
        let derived_text = feature::read_mac(&derived).unwrap();

        assert_ne!(derived_text, "a0:fa:9c:35:29:6f", "must not collide");
        assert_eq!(
            derived_text, "a2:fa:9c:35:29:6f",
            "locally administered bit"
        );

        // Deriving twice gives the same address, so bindings survive reconnects.
        let mut again = real;
        feature::derive_virtual_mac(&mut again);
        assert_eq!(again, derived);
    }

    #[test]
    fn deriving_differs_even_when_the_la_bit_is_already_set() {
        // An OR here would return the real address unchanged, the kernel
        // would see two devices with one MAC, and probe would fail -EEXIST.
        let mut value = [0x09u8, 1, 2, 3, 4, 5, 0xA2];
        let original = value;
        feature::derive_virtual_mac(&mut value);
        assert_ne!(value, original, "must differ for LA-bit addresses too");
        assert_eq!(value[6], 0xA0);
    }

    #[test]
    fn a_missing_uhid_node_explains_itself() {
        let mut features = HashMap::new();
        for (id, len) in feature::REQUIRED {
            features.insert(id, vec![id; len]);
        }
        let error = VirtualController::create_at(Path::new("/nonexistent/uhid"), "test", features)
            .expect_err("should fail");
        let message = error.to_string();
        assert!(
            message.contains("root"),
            "message should say what to do: {message}"
        );
    }
}
