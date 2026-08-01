//! Receive the hook's private Bluetooth microphone side channel.

use std::io::ErrorKind;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixDatagram;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use ds5bridge_protocol::telemetry::Metrics;

use crate::POLL_SLICE;

pub(super) struct MicrophoneReceiver {
    stop: Arc<AtomicBool>,
    failure: Arc<Mutex<Option<String>>>,
    thread: Option<std::thread::JoinHandle<()>>,
    path: PathBuf,
}

impl MicrophoneReceiver {
    pub(super) fn start(
        path: PathBuf,
        shared: Arc<ds5_audio::Shared>,
        metrics: Arc<Metrics>,
    ) -> std::io::Result<Self> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let socket = bind_runtime_socket(&path)?;
        ds5bridge_protocol::diagnostic::record(
            "microphone",
            format_args!("socket_bound path={}", path.display()),
        );
        if let Err(error) = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))
        {
            let _ = std::fs::remove_file(&path);
            return Err(error);
        }
        if let Err(error) = socket.set_read_timeout(Some(POLL_SLICE)) {
            let _ = std::fs::remove_file(&path);
            return Err(error);
        }

        let stop = Arc::new(AtomicBool::new(false));
        let failure = Arc::new(Mutex::new(None));
        let thread_stop = Arc::clone(&stop);
        let thread_failure = Arc::clone(&failure);
        let thread = match std::thread::Builder::new()
            .name("ds5-microphone-input".into())
            .spawn(move || {
                let mut frame = [0u8; ds5bridge_protocol::protocol::MIC_OPUS_FRAME_LEN + 1];
                let mut since = Instant::now();
                let mut received = 0u64;
                let mut queued = 0u64;
                let mut malformed = 0u64;
                let mut last_arrival = None;
                let mut max_gap_us = 0u128;
                let mut gaps_over_20ms = 0u64;
                let mut gaps_over_40ms = 0u64;
                let mut gaps_over_60ms = 0u64;
                while !thread_stop.load(Ordering::Relaxed) {
                    match socket.recv(&mut frame) {
                        Ok(ds5bridge_protocol::protocol::MIC_OPUS_FRAME_LEN) => {
                            let arrived = Instant::now();
                            if let Some(previous) = last_arrival.replace(arrived) {
                                let gap = arrived.duration_since(previous);
                                let gap_us = gap.as_micros();
                                if gap >= Duration::from_millis(100) {
                                    ds5bridge_protocol::diagnostic::record(
                                        "microphone",
                                        format_args!("stream_resumed gap_us={gap_us}"),
                                    );
                                }
                                max_gap_us = max_gap_us.max(gap_us);
                                gaps_over_20ms += u64::from(gap >= Duration::from_millis(20));
                                gaps_over_40ms += u64::from(gap >= Duration::from_millis(40));
                                gaps_over_60ms += u64::from(gap >= Duration::from_millis(60));
                            } else {
                                ds5bridge_protocol::diagnostic::record("microphone", "stream_started");
                            }
                            received += 1;
                            metrics.record_mic_frame();
                            let opus = frame[..ds5bridge_protocol::protocol::MIC_OPUS_FRAME_LEN]
                                .try_into()
                                .expect("fixed microphone frame length");
                            if shared.mic.push(opus) {
                                queued += 1;
                                shared.waker.wake();
                            }
                        }
                        Ok(_) => malformed += 1,
                        Err(error)
                            if matches!(
                                error.kind(),
                                ErrorKind::WouldBlock
                                    | ErrorKind::TimedOut
                                    | ErrorKind::Interrupted
                            ) => {}
                        Err(error) => {
                            ds5bridge_protocol::diagnostic::record(
                                "microphone",
                                format_args!("socket_error error={error}"),
                            );
                            if !thread_stop.load(Ordering::Relaxed) {
                                *thread_failure
                                    .lock()
                                    .unwrap_or_else(|poisoned| poisoned.into_inner()) =
                                    Some(error.to_string());
                            }
                            break;
                        }
                    }
                    if since.elapsed() >= Duration::from_secs(1) {
                        ds5bridge_protocol::diagnostic::record(
                            "microphone",
                            format_args!(
                                "window received={} queued={} malformed={} max_gap_us={} gaps_over_20ms={} gaps_over_40ms={} gaps_over_60ms={}",
                                received,
                                queued,
                                malformed,
                                max_gap_us,
                                gaps_over_20ms,
                                gaps_over_40ms,
                                gaps_over_60ms
                            ),
                        );
                        received = 0;
                        queued = 0;
                        malformed = 0;
                        max_gap_us = 0;
                        gaps_over_20ms = 0;
                        gaps_over_40ms = 0;
                        gaps_over_60ms = 0;
                        since = Instant::now();
                    }
                }
                ds5bridge_protocol::diagnostic::record("microphone", "receiver_stopped");
            }) {
            Ok(thread) => thread,
            Err(error) => {
                let _ = std::fs::remove_file(&path);
                return Err(error);
            }
        };

        Ok(Self {
            stop,
            failure,
            thread: Some(thread),
            path,
        })
    }

    pub(super) fn is_healthy(&self) -> bool {
        self.thread
            .as_ref()
            .is_some_and(|thread| !thread.is_finished())
    }

    pub(super) fn failure_reason(&self) -> Option<String> {
        self.failure
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
            .or_else(|| {
                self.thread
                    .as_ref()
                    .is_none_or(std::thread::JoinHandle::is_finished)
                    .then(|| "microphone side-channel receiver stopped unexpectedly".into())
            })
    }
}

impl Drop for MicrophoneReceiver {
    fn drop(&mut self) {
        ds5bridge_protocol::diagnostic::record(
            "microphone",
            format_args!("receiver_stop_requested path={}", self.path.display()),
        );
        self.stop.store(true, Ordering::Relaxed);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
        let _ = std::fs::remove_file(&self.path);
    }
}

fn bind_runtime_socket(path: &Path) -> std::io::Result<UnixDatagram> {
    match UnixDatagram::bind(path) {
        Ok(socket) => Ok(socket),
        Err(error) if error.kind() == ErrorKind::AddrInUse => {
            let active = UnixDatagram::unbound()
                .and_then(|probe| probe.connect(path))
                .is_ok();
            if active {
                return Err(error);
            }
            std::fs::remove_file(path)?;
            UnixDatagram::bind(path)
        }
        Err(error) => Err(error),
    }
}
