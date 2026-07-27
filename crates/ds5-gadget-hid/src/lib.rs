//! Transport reports through Linux's USB HID gadget character device.
//!
//! `usb_f_hid` owns the USB descriptors and endpoint requests. This crate owns
//! only an open `/dev/hidgN` file: writes become interrupt-IN reports, reads
//! return interrupt-OUT reports, and the two gadget HID ioctls service feature
//! `GET_REPORT` requests. ConfigFS creation and UDC binding deliberately stay
//! outside this layer so opening a transport can never mutate system topology.

use std::fs::{File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::fd::{AsRawFd, RawFd};
use std::path::{Path, PathBuf};
use std::time::Duration;

/// USB 2.0 HID gadget reports are limited to one 64-byte high-speed packet.
pub const MAX_REPORT_LENGTH: usize = 64;

const IOC_WRITE: libc::c_ulong = 1;
const IOC_READ: libc::c_ulong = 2;
const IOC_TYPE_HID_GADGET: libc::c_ulong = b'g' as libc::c_ulong;

const fn ioc(
    direction: libc::c_ulong,
    kind: libc::c_ulong,
    number: libc::c_ulong,
    size: libc::c_ulong,
) -> libc::c_ulong {
    (direction << 30) | (size << 16) | (kind << 8) | number
}

const GADGET_HID_READ_GET_REPORT_ID: libc::c_ulong = ioc(IOC_READ, IOC_TYPE_HID_GADGET, 0x41, 1);
const GADGET_HID_WRITE_GET_REPORT: libc::c_ulong = ioc(
    IOC_WRITE,
    IOC_TYPE_HID_GADGET,
    0x42,
    std::mem::size_of::<UsbHidgReport>() as libc::c_ulong,
);

#[repr(C)]
struct UsbHidgReport {
    report_id: u8,
    userspace_req: u8,
    length: u16,
    data: [u8; MAX_REPORT_LENGTH],
    padding: [u8; 4],
}

/// Whether a feature answer remains cached or asks userspace for a fresh value
/// after it has served the next matching request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FeatureMode {
    Persistent,
    RefreshAfterUse,
}

/// Readiness returned by one poll of the gadget node.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Ready {
    pub output_report: bool,
    pub get_report: bool,
    pub disconnected: bool,
}

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("cannot open {path}: {source}")]
    Open {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
    #[error("the HID gadget disconnected")]
    Disconnected,
    #[error("report is {length} bytes; USB HID gadget maximum is {MAX_REPORT_LENGTH}")]
    ReportTooLong { length: usize },
    #[error("feature report 0x{id:02X} is empty or starts with report id 0x{actual:02X}")]
    FeatureId { id: u8, actual: u8 },
    #[error("{operation} for feature report 0x{id:02X}: {source}")]
    FeatureIoctl {
        operation: &'static str,
        id: u8,
        #[source]
        source: io::Error,
    },
    #[error(transparent)]
    Io(#[from] io::Error),
}

pub type Result<T> = std::result::Result<T, Error>;

fn map_io(error: io::Error) -> Error {
    match error.raw_os_error() {
        Some(libc::ESHUTDOWN | libc::ENODEV) => Error::Disconnected,
        _ => Error::Io(error),
    }
}

/// An open Linux USB HID gadget function.
#[derive(Debug)]
pub struct GadgetHid {
    fd: File,
    path: PathBuf,
}

impl GadgetHid {
    pub fn open(path: &Path) -> Result<Self> {
        let fd = OpenOptions::new()
            .read(true)
            .write(true)
            .open(path)
            .map_err(|source| Error::Open {
                path: path.to_owned(),
                source,
            })?;
        Ok(Self {
            fd,
            path: path.to_owned(),
        })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn raw_fd(&self) -> RawFd {
        self.fd.as_raw_fd()
    }

    /// Clone the file description for a separate input or output worker.
    pub fn try_clone(&self) -> Result<Self> {
        let fd = self.fd.try_clone().map_err(map_io)?;
        Ok(Self {
            fd,
            path: self.path.clone(),
        })
    }

    /// Queue one interrupt-IN report for the USB host.
    pub fn write_input(&mut self, report: &[u8]) -> Result<()> {
        if report.len() > MAX_REPORT_LENGTH {
            return Err(Error::ReportTooLong {
                length: report.len(),
            });
        }
        self.fd.write_all(report).map_err(map_io)
    }

    /// Wait for an interrupt-OUT report or a feature `GET_REPORT` request.
    pub fn wait(&self, timeout: Duration) -> Result<Ready> {
        let mut watch = libc::pollfd {
            fd: self.fd.as_raw_fd(),
            events: libc::POLLIN | libc::POLLPRI,
            revents: 0,
        };
        let millis = timeout.as_millis().min(i32::MAX as u128) as libc::c_int;

        // Safety: one initialized pollfd lives across the call.
        let result = unsafe { libc::poll(&mut watch, 1, millis) };
        if result < 0 {
            let error = io::Error::last_os_error();
            if error.kind() == io::ErrorKind::Interrupted {
                return Ok(Ready::default());
            }
            return Err(map_io(error));
        }
        if result == 0 {
            return Ok(Ready::default());
        }

        Ok(Ready {
            output_report: watch.revents & libc::POLLIN != 0,
            get_report: watch.revents & libc::POLLPRI != 0,
            disconnected: watch.revents & (libc::POLLERR | libc::POLLHUP | libc::POLLNVAL) != 0,
        })
    }

    /// Read one interrupt-OUT report, with a bounded shutdown wait.
    pub fn read_output_within(
        &mut self,
        buffer: &mut [u8],
        timeout: Duration,
    ) -> Result<Option<usize>> {
        let ready = self.wait(timeout)?;
        if ready.disconnected {
            return Err(Error::Disconnected);
        }
        if !ready.output_report {
            return Ok(None);
        }

        match self.fd.read(buffer) {
            Ok(0) => Err(Error::Disconnected),
            Ok(length) => Ok(Some(length)),
            Err(error) if error.kind() == io::ErrorKind::Interrupted => Ok(None),
            Err(error) => Err(map_io(error)),
        }
    }

    /// Return the feature report id currently waiting for userspace.
    pub fn pending_get_report_id(&self) -> Result<u8> {
        let mut id = 0u8;
        // Safety: the ioctl writes one byte to a valid stack address and the
        // file remains open for the duration of the call.
        let result =
            unsafe { libc::ioctl(self.fd.as_raw_fd(), GADGET_HID_READ_GET_REPORT_ID, &mut id) };
        if result < 0 {
            return Err(Error::FeatureIoctl {
                operation: "read pending id",
                id,
                source: io::Error::last_os_error(),
            });
        }
        Ok(id)
    }

    /// Install or answer one feature report in `usb_f_hid`.
    ///
    /// Persistent reports can be installed after the HID function binds but
    /// before the virtual host is connected. This is required for DualSense
    /// reports 0x09, 0x20 and 0x05 because `hid-playstation` requests them
    /// synchronously while probing.
    pub fn write_feature(&self, id: u8, report: &[u8], mode: FeatureMode) -> Result<()> {
        if report.len() > MAX_REPORT_LENGTH {
            return Err(Error::ReportTooLong {
                length: report.len(),
            });
        }
        let actual = report.first().copied().unwrap_or(0);
        if id != 0 && actual != id {
            return Err(Error::FeatureId { id, actual });
        }

        let mut value = UsbHidgReport {
            report_id: id,
            userspace_req: u8::from(mode == FeatureMode::RefreshAfterUse),
            length: report.len() as u16,
            data: [0; MAX_REPORT_LENGTH],
            padding: [0; 4],
        };
        value.data[..report.len()].copy_from_slice(report);

        // Safety: the ioctl reads exactly one repr(C) structure from a valid
        // stack address while the file remains open.
        let result =
            unsafe { libc::ioctl(self.fd.as_raw_fd(), GADGET_HID_WRITE_GET_REPORT, &value) };
        if result < 0 {
            return Err(Error::FeatureIoctl {
                operation: "write response",
                id,
                source: io::Error::last_os_error(),
            });
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ioctl_layout_matches_linux_uapi() {
        assert_eq!(std::mem::size_of::<UsbHidgReport>(), 72);
        assert_eq!(GADGET_HID_READ_GET_REPORT_ID, 0x8001_6741);
        assert_eq!(GADGET_HID_WRITE_GET_REPORT, 0x4048_6742);
    }

    #[test]
    fn oversized_reports_fail_before_io() {
        let fd = File::open("/dev/null").unwrap();
        let mut gadget = GadgetHid {
            fd,
            path: PathBuf::from("/dev/null"),
        };
        assert!(matches!(
            gadget.write_input(&[0; 65]),
            Err(Error::ReportTooLong { length: 65 })
        ));
    }

    #[test]
    fn feature_id_mismatch_fails_before_ioctl() {
        let fd = File::open("/dev/null").unwrap();
        let gadget = GadgetHid {
            fd,
            path: PathBuf::from("/dev/null"),
        };
        assert!(matches!(
            gadget.write_feature(0x09, &[0x08; 20], FeatureMode::Persistent),
            Err(Error::FeatureId {
                id: 0x09,
                actual: 0x08
            })
        ));
    }

    #[test]
    fn opening_a_missing_node_names_the_path() {
        let error = GadgetHid::open(Path::new("/dev/hidg-does-not-exist")).unwrap_err();
        assert!(error.to_string().contains("hidg-does-not-exist"));
    }
}
