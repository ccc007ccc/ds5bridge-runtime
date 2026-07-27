//! Read and write the controller through the kernel's hidraw node.
//!
//! BlueZ will not hand over the L2CAP link, so the kernel's hidraw node is the
//! only way to reach the controller. That turns out to be enough: input reports
//! arrive on it, output reports go out on it, and feature reports are available
//! through `HIDIOCGFEATURE`.
//!
//! This is the one crate that needs `unsafe`, for two ioctls. Everything else in
//! the workspace forbids it.

use std::fs::{File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::fd::{AsRawFd, RawFd};
use std::path::{Path, PathBuf};
use std::time::Duration;

/// Largest report the DualSense sends or receives, with room to spare.
pub const MAX_REPORT: usize = 1024;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("cannot open {path}: {source}")]
    Open {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
    #[error("the controller disconnected")]
    Disconnected,
    #[error("feature report 0x{id:02X}: {source}")]
    Feature {
        id: u8,
        #[source]
        source: io::Error,
    },
    #[error("feature report 0x{id:02X} returned {got} bytes, expected {want}")]
    FeatureLength { id: u8, got: usize, want: usize },
    #[error(transparent)]
    Io(#[from] io::Error),
}

type Result<T> = std::result::Result<T, Error>;

/// `_IOC(_IOC_READ|_IOC_WRITE, 'H', 0x07, len)` from `linux/hidraw.h`.
///
/// Spelled out rather than pulled from a crate because it is three constants
/// and a shift, and an opaque dependency would be harder to check against the
/// kernel header than this is.
fn hidiocgfeature(len: usize) -> libc::c_ulong {
    const DIR_READ_WRITE: libc::c_ulong = 3;
    const TYPE: libc::c_ulong = b'H' as libc::c_ulong;
    const NR: libc::c_ulong = 0x07;
    (DIR_READ_WRITE << 30) | ((len as libc::c_ulong) << 16) | (TYPE << 8) | NR
}

/// Wait until `fd` has something to read, or `timeout` elapses.
///
/// This exists so a thread blocked on a descriptor can still notice that it has
/// been told to stop. A plain blocking read cannot: when the controller falls
/// silent the read never returns, the shutdown flag is never re-checked, and
/// joining that thread hangs forever — which is exactly how an early build of
/// the daemon left a claimed controller behind on `SIGTERM`.
///
/// Polling first rather than making the descriptor non-blocking is deliberate.
/// `O_NONBLOCK` lives on the open file description, so it would be shared with
/// every `try_clone` of the same descriptor, including the uhid write half,
/// where a short write would silently truncate an event. Keeping the
/// descriptors blocking and asking first costs one extra syscall per report —
/// about 0.03% of a core at the 650 Hz this controller actually delivers — and
/// removes that hazard entirely.
///
/// A signal interrupting the wait reports "nothing ready" rather than an error,
/// because the caller's next loop pass re-checks its shutdown flag, which is
/// precisely what should happen when a signal arrives.
pub fn wait_readable(fd: RawFd, timeout: Duration) -> io::Result<bool> {
    let mut watch = libc::pollfd {
        fd,
        events: libc::POLLIN,
        revents: 0,
    };
    let millis = timeout.as_millis().min(i32::MAX as u128) as libc::c_int;

    // Safety: one fully initialised `pollfd` is passed with a count of one, and
    // it lives for the whole call.
    let ready = unsafe { libc::poll(&mut watch, 1, millis) };

    if ready < 0 {
        let error = io::Error::last_os_error();
        if error.kind() == io::ErrorKind::Interrupted {
            return Ok(false);
        }
        return Err(error);
    }
    Ok(ready > 0)
}

/// An open hidraw node.
#[derive(Debug)]
pub struct HidRaw {
    fd: File,
    path: PathBuf,
}

impl HidRaw {
    pub fn open(path: &Path) -> Result<Self> {
        let fd = OpenOptions::new()
            .read(true)
            .write(true)
            .open(path)
            .map_err(|source| Error::Open {
                path: path.to_owned(),
                source,
            })?;
        Ok(HidRaw {
            fd,
            path: path.to_owned(),
        })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// A second handle on the same node, so output reports can be written
    /// from a thread other than the one blocked reading input. hidraw
    /// serialises each write into one HID report, so the two handles need no
    /// lock between them.
    pub fn try_clone(&self) -> Result<Self> {
        Ok(HidRaw {
            fd: self.fd.try_clone().map_err(|source| Error::Open {
                path: self.path.clone(),
                source,
            })?,
            path: self.path.clone(),
        })
    }

    pub fn raw_fd(&self) -> i32 {
        self.fd.as_raw_fd()
    }

    /// Read one input report, waiting at most `timeout` for one to arrive.
    ///
    /// `Ok(None)` means nothing arrived in time, which is not an error: it is
    /// the caller's chance to re-check whether it should still be running.
    ///
    /// On the hot path this is two syscalls into a caller-owned buffer, with no
    /// allocation. See [`wait_readable`] for why the wait is not skipped.
    pub fn read_report_within(
        &mut self,
        buffer: &mut [u8],
        timeout: Duration,
    ) -> Result<Option<usize>> {
        if !wait_readable(self.fd.as_raw_fd(), timeout)? {
            return Ok(None);
        }
        match self.fd.read(buffer) {
            // A hidraw node signals readable and then reads zero only when the
            // device is gone. Returning `Ok(0)` here would spin a core.
            Ok(0) => Err(Error::Disconnected),
            Ok(length) => Ok(Some(length)),
            Err(error) if error.kind() == io::ErrorKind::Interrupted => Ok(None),
            Err(error) => Err(error.into()),
        }
    }

    /// Write one output report. The first byte is the report id.
    pub fn write_report(&mut self, report: &[u8]) -> Result<()> {
        self.fd.write_all(report)?;
        Ok(())
    }

    /// Fetch a feature report.
    ///
    /// The buffer's first byte selects the report on the way in, and the whole
    /// report including its id comes back. `expected` is the length the real
    /// controller returns; a short answer means the controller is not ready
    /// rather than that the report is smaller, so it is an error.
    pub fn feature_report(&mut self, id: u8, expected: usize) -> Result<Vec<u8>> {
        let mut buffer = vec![0u8; expected.max(1)];
        buffer[0] = id;

        // Safety: the buffer is owned here and lives across the call, its length
        // matches the size encoded in the request, and the fd is valid for as
        // long as `self` is.
        let read = unsafe {
            libc::ioctl(
                self.fd.as_raw_fd(),
                hidiocgfeature(buffer.len()),
                buffer.as_mut_ptr(),
            )
        };

        if read < 0 {
            return Err(Error::Feature {
                id,
                source: io::Error::last_os_error(),
            });
        }
        let read = read as usize;
        if read != expected {
            return Err(Error::FeatureLength {
                id,
                got: read,
                want: expected,
            });
        }
        buffer.truncate(read);
        Ok(buffer)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_ioctl_request_matches_the_kernel_definition() {
        // Worked out by hand from linux/hidraw.h so a typo in the shift shows
        // up here rather than as a confusing EINVAL on a real device.
        // dir=3, size=20, type='H'=0x48, nr=0x07
        let expected: libc::c_ulong = (3 << 30) | (20 << 16) | (0x48 << 8) | 0x07;
        assert_eq!(hidiocgfeature(20), expected);
        assert_eq!(hidiocgfeature(20), 0xC014_4807);
    }

    #[test]
    fn waiting_on_a_silent_descriptor_gives_up_instead_of_hanging() {
        // A pipe with nothing in it stands in for a controller that has stopped
        // sending. The point of the whole mechanism is that this returns.
        let mut ends = [0 as libc::c_int; 2];
        // Safety: `pipe` fills two ints; the array is sized for exactly that.
        assert_eq!(unsafe { libc::pipe(ends.as_mut_ptr()) }, 0);
        let (read_end, write_end) = (ends[0], ends[1]);

        let started = std::time::Instant::now();
        let ready = wait_readable(read_end, Duration::from_millis(50)).expect("poll failed");
        assert!(!ready, "nothing was written, so nothing can be ready");
        assert!(
            started.elapsed() >= Duration::from_millis(40),
            "it must actually wait rather than return at once"
        );

        // With a byte queued it should report ready without waiting at all.
        // Safety: writing one byte from a valid stack address to our own pipe.
        assert_eq!(
            unsafe { libc::write(write_end, [7u8].as_ptr().cast(), 1) },
            1
        );
        let started = std::time::Instant::now();
        assert!(wait_readable(read_end, Duration::from_secs(30)).expect("poll failed"));
        assert!(
            started.elapsed() < Duration::from_secs(1),
            "a queued byte must not be delayed by the timeout"
        );

        // Safety: both descriptors are ours and are not used again.
        unsafe {
            libc::close(read_end);
            libc::close(write_end);
        }
    }

    #[test]
    fn opening_a_missing_node_names_the_path() {
        let error = HidRaw::open(Path::new("/dev/hidraw-nonexistent")).expect_err("should fail");
        assert!(error.to_string().contains("hidraw-nonexistent"));
    }
}
