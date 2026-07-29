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

use ds5_usb::{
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
        Ok(Self {
            file,
            path: path.to_owned(),
        })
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

        let mut watch = libc::pollfd {
            fd: self.file.as_raw_fd(),
            events: libc::POLLOUT,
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
            return Err(map_endpoint_error(error));
        }
        if result == 0 {
            return Ok(None);
        }
        if watch.revents & (libc::POLLERR | libc::POLLHUP | libc::POLLNVAL) != 0 {
            return Err(Error::Disconnected);
        }
        if watch.revents & libc::POLLOUT == 0 {
            return Ok(None);
        }

        match self.file.write(report) {
            Ok(actual) if actual == report.len() => Ok(Some(())),
            Ok(actual) => Err(Error::ShortWrite {
                expected: report.len(),
                actual,
            }),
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
        Ok(Self {
            file,
            path: path.to_owned(),
        })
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
        let mut watch = libc::pollfd {
            fd: self.file.as_raw_fd(),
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
            return Err(map_endpoint_error(error));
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

        match self.file.read(buffer) {
            Ok(0) => Err(Error::Disconnected),
            Ok(length) => Ok(Some(length)),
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
        let mut input = FunctionFsInput {
            file,
            path: PathBuf::from("/dev/null"),
        };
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
        let mut input = FunctionFsInput {
            file,
            path: PathBuf::from("/test/functionfs/ep84"),
        };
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
        let mut input = FunctionFsInput {
            file,
            path: PathBuf::from("/test/functionfs/ep84"),
        };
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
