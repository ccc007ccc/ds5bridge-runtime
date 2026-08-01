//! Event-driven USB Audio alternate-setting state from the gadget module.

#![allow(unsafe_code)]

use std::fs::{File, OpenOptions};
use std::io::{self, Read};
use std::os::fd::AsRawFd;
use std::path::Path;
use std::time::Duration;

const STATE_LEN: usize = 8;
const VERSION: u8 = 1;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct UacState {
    pub playback_active: bool,
    pub capture_active: bool,
    pub generation: u32,
}

pub struct UacStateReader {
    file: File,
}

impl UacStateReader {
    pub fn open(path: &Path) -> io::Result<Self> {
        OpenOptions::new()
            .read(true)
            .open(path)
            .map(|file| Self { file })
    }

    /// Wait for an initial snapshot or the next alternate-setting change.
    pub fn next_within(&mut self, timeout: Duration) -> io::Result<Option<UacState>> {
        let mut watch = libc::pollfd {
            fd: self.file.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        let millis = timeout.as_millis().min(i32::MAX as u128) as libc::c_int;
        // Safety: one initialized pollfd remains valid for the call.
        let ready = unsafe { libc::poll(&mut watch, 1, millis) };
        if ready < 0 {
            let error = io::Error::last_os_error();
            return if error.kind() == io::ErrorKind::Interrupted {
                Ok(None)
            } else {
                Err(error)
            };
        }
        if ready == 0 {
            return Ok(None);
        }

        let mut raw = [0u8; STATE_LEN];
        self.file.read_exact(&mut raw)?;
        if raw[0] != VERSION || raw[3] != 0 || raw[1] > 1 || raw[2] > 1 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "unsupported ds5bridge UAC state record",
            ));
        }
        Ok(Some(UacState {
            playback_active: raw[1] != 0,
            capture_active: raw[2] != 0,
            generation: u32::from_le_bytes(raw[4..8].try_into().expect("fixed state length")),
        }))
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn state_record_layout_is_fixed() {
        let raw = [1, 1, 0, 0, 0x78, 0x56, 0x34, 0x12];
        assert_eq!(
            u32::from_le_bytes(raw[4..8].try_into().unwrap()),
            0x1234_5678
        );
    }
}
