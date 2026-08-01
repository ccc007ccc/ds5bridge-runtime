//! FunctionFS transport for the native HID interface.
//!
//! The caller owns the FunctionFS mount and ConfigFS topology.  Priming writes
//! only descriptors and an empty string table to an already-mounted `ep0`.
//! Linking the function and binding a UDC are deliberately separate privileged
//! operations.

use std::fs::{File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::fd::{AsRawFd, RawFd};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::time::Duration;

use ds5bridge_protocol::usb::{
    functionfs_empty_strings_block, functionfs_hid_descriptor_block, ControlRequest,
    HidControlAction, HidControlState, HidReportType,
};

const EVENT_LENGTH: usize = 12;
const EVENT_BIND: u8 = 0;
const EVENT_UNBIND: u8 = 1;
const EVENT_ENABLE: u8 = 2;
const EVENT_DISABLE: u8 = 3;
const EVENT_SETUP: u8 = 4;
const EVENT_SUSPEND: u8 = 5;
const EVENT_RESUME: u8 = 6;
const USB_DIRECTION_IN: u8 = 0x80;
const IOCB_CMD_PREAD: u16 = 0;
const IOCB_CMD_PWRITE: u16 = 1;

type AioContextId = libc::c_ulong;

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
struct AioEvent {
    data: u64,
    object: u64,
    result: i64,
    result2: i64,
}

#[derive(Clone, Copy, Debug)]
enum CancelOutcome {
    Cancelled(AioEvent),
    CompletionWon(AioEvent),
}

/// One native-Linux AIO queue for one FunctionFS endpoint.
///
/// FunctionFS has no endpoint `.poll` implementation. Its synchronous
/// read/write path therefore cannot be given a completion timeout with
/// `poll(2)`: after `usb_ep_queue()` it waits until the host or an endpoint
/// disable completes the request. The kernel's asynchronous path installs
/// `ffs_aio_cancel`, which dequeues that exact USB request. Native AIO is used
/// directly here so a timeout owns and reaps the cancellation before the
/// borrowed report buffer can leave scope.
#[derive(Debug)]
struct AioContext {
    id: AioContextId,
}

impl AioContext {
    fn new() -> io::Result<Self> {
        let mut id = 0;
        // Safety: io_setup writes one context identifier to a valid pointer.
        let result = unsafe { libc::syscall(libc::SYS_io_setup, 1u32, &mut id) };
        if result < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(Self { id })
    }

    fn transfer(
        &self,
        fd: RawFd,
        opcode: u16,
        buffer: *mut u8,
        length: usize,
        timeout: Duration,
    ) -> io::Result<Option<usize>> {
        // Safety: all-zero is the kernel ABI's documented empty iocb. Every
        // field used by PREAD/PWRITE is initialized below before submission.
        let mut request: libc::iocb = unsafe { std::mem::zeroed() };
        request.aio_lio_opcode = opcode;
        request.aio_fildes = fd.try_into().map_err(|_| {
            io::Error::new(io::ErrorKind::InvalidInput, "negative endpoint descriptor")
        })?;
        request.aio_buf = buffer as usize as u64;
        request.aio_nbytes = length as u64;
        request.aio_offset = 0;

        let mut request_pointer = &mut request as *mut libc::iocb;
        // Safety: the context is live, the iocb pointer array contains one
        // initialized request, and request plus its borrowed buffer remain in
        // scope until completion or a fully reaped cancellation below.
        let submitted = unsafe {
            libc::syscall(
                libc::SYS_io_submit,
                self.id,
                1 as libc::c_long,
                &mut request_pointer,
            )
        };
        if submitted < 0 {
            return Err(io::Error::last_os_error());
        }
        if submitted != 1 {
            return Err(io::Error::other(format!(
                "io_submit accepted {submitted} of 1 endpoint request"
            )));
        }

        match self.get_event(Some(timeout)) {
            Ok(Some(event)) => Self::event_result(event).map(Some),
            Ok(None) => self.finish_wait(&mut request, None),
            Err(wait_error) => self.finish_wait(&mut request, Some(wait_error)),
        }
    }

    fn finish_wait(
        &self,
        request: &mut libc::iocb,
        wait_error: Option<io::Error>,
    ) -> io::Result<Option<usize>> {
        match self.cancel_and_reap(request)? {
            CancelOutcome::Cancelled(_event) => {
                // The cancellation completion is intentionally discarded, but
                // it still has to be reaped before the borrowed buffer returns.
                match wait_error {
                    Some(error) => Err(error),
                    None => Ok(None),
                }
            }
            CancelOutcome::CompletionWon(event) => Self::event_result(event).map(Some),
        }
    }

    fn get_event(&self, timeout: Option<Duration>) -> io::Result<Option<AioEvent>> {
        let mut event = AioEvent::default();
        let mut timespec = timeout.map(duration_to_timespec);
        let timeout_pointer = timespec
            .as_mut()
            .map_or(std::ptr::null_mut(), |value| value as *mut libc::timespec);
        // Safety: the context is live, event has space for one result and the
        // optional timespec remains valid for the syscall.
        let result = unsafe {
            libc::syscall(
                libc::SYS_io_getevents,
                self.id,
                1 as libc::c_long,
                1 as libc::c_long,
                &mut event,
                timeout_pointer,
            )
        };
        if result < 0 {
            return Err(io::Error::last_os_error());
        }
        match result {
            0 => Ok(None),
            1 => Ok(Some(event)),
            actual => Err(io::Error::other(format!(
                "io_getevents returned {actual} events for a one-event queue"
            ))),
        }
    }

    fn cancel_and_reap(&self, request: &mut libc::iocb) -> io::Result<CancelOutcome> {
        let mut event = AioEvent::default();
        // Safety: request is the exact live iocb submitted to this context and
        // FunctionFS's cancel callback synchronously dequeues its USB request.
        let result = unsafe {
            libc::syscall(
                libc::SYS_io_cancel,
                self.id,
                request as *mut libc::iocb,
                &mut event,
            )
        };
        if result == 0 {
            // Older Linux AIO implementations returned the cancelled event
            // directly instead of queueing it.
            return Ok(CancelOutcome::Cancelled(event));
        }

        let cancel_error = io::Error::last_os_error();
        // Current Linux reports a successfully initiated asynchronous cancel
        // as EINPROGRESS and posts its completion to the AIO ring. Any other
        // result means completion won the lookup/cancel race (or cancellation
        // was unavailable), so the reaped event remains the authoritative I/O
        // result instead of being misreported as a timeout.
        let event = match self.reap_event() {
            Ok(event) => event,
            Err(_) => return Err(cancel_error),
        };
        if cancel_error.raw_os_error() == Some(libc::EINPROGRESS) {
            Ok(CancelOutcome::Cancelled(event))
        } else {
            Ok(CancelOutcome::CompletionWon(event))
        }
    }

    fn reap_event(&self) -> io::Result<AioEvent> {
        loop {
            match self.get_event(None) {
                Ok(Some(event)) => return Ok(event),
                Ok(None) => continue,
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                Err(error) => return Err(error),
            }
        }
    }

    fn event_result(event: AioEvent) -> io::Result<usize> {
        if event.result < 0 {
            let errno = i32::try_from(-event.result).unwrap_or(libc::EIO);
            return Err(io::Error::from_raw_os_error(errno));
        }
        usize::try_from(event.result)
            .map_err(|_| io::Error::other("endpoint result does not fit usize"))
    }
}

impl Drop for AioContext {
    fn drop(&mut self) {
        // Safety: endpoint methods never return with an outstanding request,
        // so destroying this live context cannot outlive a borrowed buffer.
        let _ = unsafe { libc::syscall(libc::SYS_io_destroy, self.id) };
    }
}

fn duration_to_timespec(duration: Duration) -> libc::timespec {
    libc::timespec {
        tv_sec: duration.as_secs().min(libc::time_t::MAX as u64) as libc::time_t,
        tv_nsec: duration.subsec_nanos().into(),
    }
}

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("cannot open FunctionFS path {path}: {source}")]
    Open {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
    #[error("cannot write FunctionFS {operation} to {path}: {source}")]
    Prime {
        path: PathBuf,
        operation: &'static str,
        #[source]
        source: io::Error,
    },
    #[error("FunctionFS ep0 I/O: {0}")]
    Ep0(#[source] io::Error),
    #[error("FunctionFS endpoint I/O: {0}")]
    Endpoint(#[source] io::Error),
    #[error("FunctionFS returned unknown event type {0}")]
    UnknownEvent(u8),
    #[error("host sent {actual} bytes for a {expected}-byte control report")]
    ControlLength { expected: usize, actual: usize },
    #[error("report is {length} bytes; USB HID endpoint maximum is 64")]
    ReportTooLong { length: usize },
    #[error("FunctionFS endpoint accepted {actual} of {expected} report bytes")]
    ShortWrite { expected: usize, actual: usize },
    #[error("FunctionFS endpoint disconnected")]
    Disconnected,
}

pub type Result<T> = std::result::Result<T, Error>;

fn map_endpoint_error(error: io::Error) -> Error {
    match error.raw_os_error() {
        Some(libc::ESHUTDOWN | libc::ENODEV) => Error::Disconnected,
        _ => Error::Endpoint(error),
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Event {
    Bind,
    Unbind,
    Enable,
    Disable,
    Setup(ControlRequest),
    Suspend,
    Resume,
}

impl Event {
    fn parse(raw: [u8; EVENT_LENGTH]) -> Result<Self> {
        match raw[8] {
            EVENT_BIND => Ok(Self::Bind),
            EVENT_UNBIND => Ok(Self::Unbind),
            EVENT_ENABLE => Ok(Self::Enable),
            EVENT_DISABLE => Ok(Self::Disable),
            EVENT_SETUP => Ok(Self::Setup(ControlRequest::from_usb_bytes(
                raw[..8].try_into().expect("fixed event setup length"),
            ))),
            EVENT_SUSPEND => Ok(Self::Suspend),
            EVENT_RESUME => Ok(Self::Resume),
            event => Err(Error::UnknownEvent(event)),
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ReceivedControlReport {
    pub report_type: HidReportType,
    pub report_id: u8,
    pub data: Vec<u8>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ServiceResult {
    pub event: Event,
    pub received_report: Option<ReceivedControlReport>,
}

#[derive(Debug)]
pub struct FunctionFsHid {
    ep0: File,
    root: PathBuf,
}

impl FunctionFsHid {
    pub fn prime(root: &Path) -> Result<Self> {
        let path = root.join("ep0");
        let mut ep0 = OpenOptions::new()
            .read(true)
            .write(true)
            .open(&path)
            .map_err(|source| Error::Open {
                path: path.clone(),
                source,
            })?;
        ep0.write_all(&functionfs_hid_descriptor_block())
            .map_err(|source| Error::Prime {
                path: path.clone(),
                operation: "descriptors",
                source,
            })?;
        ep0.write_all(&functionfs_empty_strings_block())
            .map_err(|source| Error::Prime {
                path,
                operation: "strings",
                source,
            })?;
        Ok(Self {
            ep0,
            root: root.to_owned(),
        })
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn raw_ep0_fd(&self) -> RawFd {
        self.ep0.as_raw_fd()
    }

    pub fn input_path(&self) -> PathBuf {
        self.root.join("ep84")
    }

    pub fn output_path(&self) -> PathBuf {
        self.root.join("ep03")
    }

    pub fn open_endpoints(&self) -> Result<(FunctionFsInput, FunctionFsOutput)> {
        let input_path = self.input_path();
        let output_path = self.output_path();
        Ok((
            FunctionFsInput::open(&input_path)?,
            FunctionFsOutput::open(&output_path)?,
        ))
    }

    pub fn next_event(&mut self) -> Result<Event> {
        let mut raw = [0u8; EVENT_LENGTH];
        self.ep0.read_exact(&mut raw).map_err(Error::Ep0)?;
        Event::parse(raw)
    }

    /// Wait for one ep0 event with a bounded shutdown interval.
    pub fn next_event_within(&mut self, timeout: Duration) -> Result<Option<Event>> {
        let mut watch = libc::pollfd {
            fd: self.ep0.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        let milliseconds = timeout.as_millis().min(i32::MAX as u128) as i32;
        // Safety: one initialized pollfd remains valid for the call.
        let result = unsafe { libc::poll(&mut watch, 1, milliseconds) };
        if result < 0 {
            let error = io::Error::last_os_error();
            if error.kind() == io::ErrorKind::Interrupted {
                return Ok(None);
            }
            return Err(Error::Ep0(error));
        }
        if result == 0 {
            return Ok(None);
        }
        if watch.revents & (libc::POLLERR | libc::POLLHUP | libc::POLLNVAL) != 0 {
            return Err(Error::Disconnected);
        }
        if watch.revents & libc::POLLIN == 0 {
            return Ok(None);
        }
        self.next_event().map(Some)
    }

    pub fn service_next(&mut self, state: &mut HidControlState) -> Result<ServiceResult> {
        let event = self.next_event()?;
        self.service_event(state, event)
    }

    pub fn service_next_within(
        &mut self,
        state: &mut HidControlState,
        timeout: Duration,
    ) -> Result<Option<ServiceResult>> {
        let Some(event) = self.next_event_within(timeout)? else {
            return Ok(None);
        };
        self.service_event(state, event).map(Some)
    }

    fn service_event(
        &mut self,
        state: &mut HidControlState,
        event: Event,
    ) -> Result<ServiceResult> {
        let Event::Setup(control) = event else {
            return Ok(ServiceResult {
                event,
                received_report: None,
            });
        };

        let received_report = match state.handle(control) {
            HidControlAction::Send(data) => {
                self.ep0.write_all(&data).map_err(Error::Ep0)?;
                None
            }
            HidControlAction::Receive {
                report_type,
                report_id,
                length,
            } => {
                let mut data = vec![0u8; length];
                let actual = self.ep0.read(&mut data).map_err(Error::Ep0)?;
                if actual != length {
                    return Err(Error::ControlLength {
                        expected: length,
                        actual,
                    });
                }
                Some(ReceivedControlReport {
                    report_type,
                    report_id,
                    data,
                })
            }
            HidControlAction::Acknowledge => {
                self.complete_out_status()?;
                None
            }
            HidControlAction::Stall => {
                self.stall(control.request_type & USB_DIRECTION_IN != 0)?;
                None
            }
        };

        Ok(ServiceResult {
            event,
            received_report,
        })
    }

    fn complete_out_status(&self) -> Result<()> {
        let mut byte = 0u8;
        // FunctionFS completes a zero-length OUT request through read(2).
        // Safety: ep0 stays open and the pointer is valid even though count is
        // zero, so the kernel will not dereference it.
        let result = unsafe { libc::read(self.ep0.as_raw_fd(), (&mut byte as *mut u8).cast(), 0) };
        if result < 0 {
            return Err(Error::Ep0(io::Error::last_os_error()));
        }
        Ok(())
    }

    fn stall(&self, direction_in: bool) -> Result<()> {
        let mut byte = 0u8;
        // FunctionFS stalls by attempting the wrong ep0 direction.
        // Safety: both calls use a valid one-byte stack buffer and an open fd.
        let result = unsafe {
            if direction_in {
                libc::read(self.ep0.as_raw_fd(), (&mut byte as *mut u8).cast(), 1)
            } else {
                libc::write(self.ep0.as_raw_fd(), (&byte as *const u8).cast(), 1)
            }
        };
        if result >= 0 {
            return Ok(());
        }
        let error = io::Error::last_os_error();
        if matches!(error.raw_os_error(), Some(libc::EL2HLT | libc::ESRCH)) {
            Ok(())
        } else {
            Err(Error::Ep0(error))
        }
    }
}

#[derive(Debug)]
pub struct FunctionFsInput {
    file: File,
    path: PathBuf,
    aio: AioContext,
}

impl FunctionFsInput {
    pub fn open(path: &Path) -> Result<Self> {
        let file = OpenOptions::new()
            .write(true)
            .custom_flags(libc::O_NONBLOCK | libc::O_CLOEXEC)
            .open(path)
            .map_err(|source| Error::Open {
                path: path.to_owned(),
                source,
            })?;
        Self::from_file(file, path.to_owned())
    }

    fn from_file(file: File, path: PathBuf) -> Result<Self> {
        let aio = AioContext::new().map_err(map_endpoint_error)?;
        Ok(Self { file, path, aio })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn raw_fd(&self) -> RawFd {
        self.file.as_raw_fd()
    }

    pub fn write_report(&mut self, report: &[u8]) -> Result<()> {
        if report.len() > 64 {
            return Err(Error::ReportTooLong {
                length: report.len(),
            });
        }
        self.file.write_all(report).map_err(map_endpoint_error)
    }

    /// Write one interrupt-IN report without allowing shutdown to wait on a
    /// host that has stopped polling the endpoint.
    pub fn write_report_within(&mut self, report: &[u8], timeout: Duration) -> Result<Option<()>> {
        if report.len() > 64 {
            return Err(Error::ReportTooLong {
                length: report.len(),
            });
        }

        match self.aio.transfer(
            self.file.as_raw_fd(),
            IOCB_CMD_PWRITE,
            report.as_ptr().cast_mut(),
            report.len(),
            timeout,
        ) {
            Ok(Some(actual)) if actual == report.len() => Ok(Some(())),
            Ok(Some(actual)) => Err(Error::ShortWrite {
                expected: report.len(),
                actual,
            }),
            Ok(None) => Ok(None),
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::Interrupted | io::ErrorKind::WouldBlock
                ) =>
            {
                Ok(None)
            }
            Err(error) => Err(map_endpoint_error(error)),
        }
    }
}

#[derive(Debug)]
pub struct FunctionFsOutput {
    file: File,
    path: PathBuf,
    aio: AioContext,
}

impl FunctionFsOutput {
    pub fn open(path: &Path) -> Result<Self> {
        let file = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NONBLOCK | libc::O_CLOEXEC)
            .open(path)
            .map_err(|source| Error::Open {
                path: path.to_owned(),
                source,
            })?;
        Self::from_file(file, path.to_owned())
    }

    fn from_file(file: File, path: PathBuf) -> Result<Self> {
        let aio = AioContext::new().map_err(map_endpoint_error)?;
        Ok(Self { file, path, aio })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn raw_fd(&self) -> RawFd {
        self.file.as_raw_fd()
    }

    pub fn read_report_within(
        &mut self,
        buffer: &mut [u8],
        timeout: Duration,
    ) -> Result<Option<usize>> {
        match self.aio.transfer(
            self.file.as_raw_fd(),
            IOCB_CMD_PREAD,
            buffer.as_mut_ptr(),
            buffer.len(),
            timeout,
        ) {
            Ok(Some(0)) => Err(Error::Disconnected),
            Ok(Some(length)) => Ok(Some(length)),
            Ok(None) => Ok(None),
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::Interrupted | io::ErrorKind::WouldBlock
                ) =>
            {
                Ok(None)
            }
            Err(error) => Err(map_endpoint_error(error)),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::os::fd::{FromRawFd, IntoRawFd};
    use std::os::unix::net::UnixStream;

    use super::*;

    fn setup_event(control: ControlRequest) -> [u8; EVENT_LENGTH] {
        let mut event = [0u8; EVENT_LENGTH];
        event[0] = control.request_type;
        event[1] = control.request;
        event[2..4].copy_from_slice(&control.value.to_le_bytes());
        event[4..6].copy_from_slice(&control.index.to_le_bytes());
        event[6..8].copy_from_slice(&control.length.to_le_bytes());
        event[8] = EVENT_SETUP;
        event
    }

    fn test_pair() -> (FunctionFsHid, UnixStream) {
        let (client, server) = UnixStream::pair().unwrap();
        // Safety: ownership of this descriptor moves out of client exactly
        // once and File has the same owned-fd representation.
        let ep0 = unsafe { File::from_raw_fd(client.into_raw_fd()) };
        (
            FunctionFsHid {
                ep0,
                root: PathBuf::from("/test/functionfs"),
            },
            server,
        )
    }

    #[test]
    fn parses_lifecycle_and_setup_events() {
        let mut raw = [0u8; EVENT_LENGTH];
        raw[8] = EVENT_ENABLE;
        assert_eq!(Event::parse(raw).unwrap(), Event::Enable);

        let control = ControlRequest {
            request_type: 0xa1,
            request: 1,
            value: 0x0309,
            index: 0,
            length: 20,
        };
        assert_eq!(
            Event::parse(setup_event(control)).unwrap(),
            Event::Setup(control)
        );
    }

    #[test]
    fn bounded_ep0_wait_returns_without_an_event() {
        let (mut functionfs, _host) = test_pair();
        let started = std::time::Instant::now();
        assert_eq!(
            functionfs
                .next_event_within(Duration::from_millis(20))
                .unwrap(),
            None
        );
        assert!(started.elapsed() >= Duration::from_millis(10));
    }

    #[test]
    fn virtual_endpoint_paths_preserve_native_addresses() {
        let (functionfs, _host) = test_pair();
        assert_eq!(functionfs.input_path(), Path::new("/test/functionfs/ep84"));
        assert_eq!(functionfs.output_path(), Path::new("/test/functionfs/ep03"));
    }

    #[test]
    fn service_returns_a_cached_feature_over_ep0() {
        let (mut functionfs, mut host) = test_pair();
        let mut state = HidControlState::default();
        let feature = [0x09u8; 20];
        state.insert_feature(0x09, &feature).unwrap();
        host.write_all(&setup_event(ControlRequest {
            request_type: 0xa1,
            request: 1,
            value: 0x0309,
            index: 0,
            length: 20,
        }))
        .unwrap();

        let result = functionfs.service_next(&mut state).unwrap();
        assert_eq!(result.received_report, None);
        let mut response = [0u8; 20];
        host.read_exact(&mut response).unwrap();
        assert_eq!(response, feature);
    }

    #[test]
    fn service_receives_one_control_output_report() {
        let (mut functionfs, mut host) = test_pair();
        let mut state = HidControlState::default();
        let report = [0x02u8; 48];
        host.write_all(&setup_event(ControlRequest {
            request_type: 0x21,
            request: 9,
            value: 0x0202,
            index: 0,
            length: 48,
        }))
        .unwrap();
        host.write_all(&report).unwrap();

        let result = functionfs.service_next(&mut state).unwrap();
        assert_eq!(
            result.received_report,
            Some(ReceivedControlReport {
                report_type: HidReportType::Output,
                report_id: 2,
                data: report.to_vec(),
            })
        );
    }

    #[test]
    fn service_receives_native_power_control_feature_report() {
        let (mut functionfs, mut host) = test_pair();
        let mut state = HidControlState::default();
        let mut report = [0u8; 48];
        report[0] = 0x08;
        report[1] = 0x02;
        host.write_all(&setup_event(ControlRequest {
            request_type: 0x21,
            request: 9,
            value: 0x0308,
            index: 0,
            length: 48,
        }))
        .unwrap();
        host.write_all(&report).unwrap();

        let result = functionfs.service_next(&mut state).unwrap();
        assert_eq!(
            result.received_report,
            Some(ReceivedControlReport {
                report_type: HidReportType::Feature,
                report_id: 0x08,
                data: report.to_vec(),
            })
        );
    }

    #[test]
    fn oversized_interrupt_input_fails_before_io() {
        let file = File::open("/dev/null").unwrap();
        let mut input = FunctionFsInput::from_file(file, PathBuf::from("/dev/null")).unwrap();
        assert!(matches!(
            input.write_report(&[0; 65]),
            Err(Error::ReportTooLong { length: 65 })
        ));
        assert!(matches!(
            input.write_report_within(&[0; 65], Duration::ZERO),
            Err(Error::ReportTooLong { length: 65 })
        ));
    }

    #[test]
    fn bounded_interrupt_input_writes_one_complete_report() {
        let (endpoint, mut host) = UnixStream::pair().unwrap();
        // Safety: ownership of this descriptor moves out of endpoint exactly
        // once and File has the same owned-fd representation.
        let file = unsafe { File::from_raw_fd(endpoint.into_raw_fd()) };
        let mut input =
            FunctionFsInput::from_file(file, PathBuf::from("/test/functionfs/ep84")).unwrap();
        let report = [0x5a; 64];

        assert_eq!(
            input
                .write_report_within(&report, Duration::from_millis(20))
                .unwrap(),
            Some(())
        );
        let mut received = [0u8; 64];
        host.read_exact(&mut received).unwrap();
        assert_eq!(received, report);
    }

    #[test]
    fn data_endpoints_open_nonblocking_for_bounded_shutdown() {
        let path = Path::new("/dev/null");

        let input = FunctionFsInput::open(path).unwrap();
        let output = FunctionFsOutput::open(path).unwrap();
        for fd in [input.raw_fd(), output.raw_fd()] {
            // Safety: both descriptors remain owned and open for this call.
            let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
            assert!(flags >= 0);
            assert_ne!(flags & libc::O_NONBLOCK, 0);
        }
    }

    #[test]
    fn bounded_interrupt_input_does_not_block_on_a_full_endpoint() {
        let (mut endpoint, _host) = UnixStream::pair().unwrap();
        endpoint.set_nonblocking(true).unwrap();
        let fill = [0u8; 4096];
        loop {
            match endpoint.write(&fill) {
                Ok(_) => {}
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => break,
                Err(error) => panic!("cannot fill test endpoint: {error}"),
            }
        }
        // Safety: ownership of this descriptor moves out of endpoint exactly
        // once and File has the same owned-fd representation.
        let file = unsafe { File::from_raw_fd(endpoint.into_raw_fd()) };
        let mut input =
            FunctionFsInput::from_file(file, PathBuf::from("/test/functionfs/ep84")).unwrap();
        let started = std::time::Instant::now();

        assert_eq!(
            input
                .write_report_within(&[0x5a; 64], Duration::from_millis(20))
                .unwrap(),
            None
        );
        assert!(started.elapsed() < Duration::from_secs(1));
    }

    #[test]
    fn priming_a_missing_mount_names_ep0() {
        let error = FunctionFsHid::prime(Path::new("/functionfs-not-mounted")).unwrap_err();
        assert!(error.to_string().contains("functionfs-not-mounted/ep0"));
    }
}
