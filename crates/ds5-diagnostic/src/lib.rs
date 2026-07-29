//! Low-overhead, opt-in diagnostic logging.
//!
//! The bridge has several timing-sensitive workers.  Writing a file from one
//! of those workers directly would add an unbounded blocking operation to the
//! path being measured.  This crate therefore accepts records with
//! `try_send()` into a bounded queue and has one ordinary thread own the file.
//! A record is flushed as soon as it is written.  When the queue is full the
//! producer drops the record and increments a counter instead of waiting.

#![forbid(unsafe_code)]

use std::fmt::Display;
use std::fs::{File, OpenOptions};
use std::io::{self, BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, SyncSender, TrySendError};
use std::sync::{Arc, OnceLock};
use std::thread::{self, JoinHandle};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

const QUEUE_CAPACITY: usize = 2048;

static GLOBAL: OnceLock<Arc<Logger>> = OnceLock::new();

enum Command {
    Line(String),
    Stop,
}

struct Logger {
    tx: SyncSender<Command>,
    active: AtomicBool,
    dropped: AtomicU64,
    started: Instant,
    path: PathBuf,
    thread: std::sync::Mutex<Option<JoinHandle<()>>>,
}

/// Owns the diagnostic writer.  Dropping it stops and joins the writer after
/// flushing all records that were accepted by the queue.
pub struct Guard {
    logger: Arc<Logger>,
}

#[derive(Debug)]
pub enum InstallError {
    Io(io::Error),
    AlreadyInstalled,
}

impl std::fmt::Display for InstallError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Io(error) => write!(f, "diagnostic log: {error}"),
            Self::AlreadyInstalled => f.write_str("diagnostic logger is already installed"),
        }
    }
}

impl std::error::Error for InstallError {}

/// Install the process-wide logger.  The daemon has one lifetime, so a
/// process-wide sink avoids threading a logger through every protocol layer.
pub fn install(path: impl AsRef<Path>) -> Result<Guard, InstallError> {
    let path = path.as_ref().to_path_buf();
    if let Some(parent) = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
    {
        std::fs::create_dir_all(parent).map_err(InstallError::Io)?;
    }
    // Open synchronously so a typo or permission problem is reported before a
    // controller is claimed.
    let file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
        .map_err(InstallError::Io)?;
    let (tx, rx) = mpsc::sync_channel(QUEUE_CAPACITY);
    let logger = Arc::new_cyclic(|weak| {
        let weak = weak.clone();
        let thread = thread::Builder::new()
            .name("ds5-diagnostic-log".into())
            .spawn(move || writer_loop(file, rx, weak))
            .expect("diagnostic writer thread creation cannot fail after file open");
        Logger {
            tx,
            active: AtomicBool::new(true),
            dropped: AtomicU64::new(0),
            started: Instant::now(),
            path,
            thread: std::sync::Mutex::new(Some(thread)),
        }
    });
    GLOBAL
        .set(Arc::clone(&logger))
        .map_err(|_| InstallError::AlreadyInstalled)?;
    record(
        "diagnostic",
        format_args!("installed path={}", logger.path.display()),
    );
    Ok(Guard { logger })
}

/// Record one line if diagnostics are enabled.  This function never waits for
/// the file writer.
pub fn record(component: &str, message: impl Display) {
    let Some(logger) = GLOBAL.get() else {
        return;
    };
    if !logger.active.load(Ordering::Relaxed) {
        return;
    }
    let elapsed_ns = logger.started.elapsed().as_nanos();
    let wall_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis())
        .unwrap_or_default();
    let thread = thread::current();
    let thread_name = thread.name().unwrap_or("unnamed");
    let line = format!(
        "wall_ms={wall_ms} mono_ns={elapsed_ns} pid={} thread={} component={} {}",
        std::process::id(),
        thread_name,
        component,
        message
    );
    match logger.tx.try_send(Command::Line(line)) {
        Ok(()) => {}
        Err(TrySendError::Full(_)) => {
            logger.dropped.fetch_add(1, Ordering::Relaxed);
        }
        Err(TrySendError::Disconnected(_)) => {}
    }
}

/// Whether a process-wide logger is active.
pub fn enabled() -> bool {
    GLOBAL
        .get()
        .is_some_and(|logger| logger.active.load(Ordering::Relaxed))
}

fn writer_loop(file: File, rx: mpsc::Receiver<Command>, logger: std::sync::Weak<Logger>) {
    let mut writer = BufWriter::new(file);
    while let Ok(command) = rx.recv() {
        match command {
            Command::Line(line) => {
                if writer.write_all(line.as_bytes()).is_err() || writer.write_all(b"\n").is_err() {
                    break;
                }
                // Flush and sync per record: a sudden reboot should leave a
                // useful prefix in the file, while all blocking I/O stays off
                // the timing-sensitive producers.
                if writer.flush().is_err() || writer.get_ref().sync_data().is_err() {
                    break;
                }
            }
            Command::Stop => break,
        }
    }
    let _ = writer.flush();
    let _ = writer.get_ref().sync_data();
    if let Some(logger) = logger.upgrade() {
        logger.active.store(false, Ordering::Release);
    }
}

impl Guard {
    /// Number of records dropped because the bounded queue was full.
    pub fn dropped(&self) -> u64 {
        self.logger.dropped.load(Ordering::Relaxed)
    }
}

impl Drop for Guard {
    fn drop(&mut self) {
        self.logger.active.store(false, Ordering::Release);
        let _ = self.logger.tx.send(Command::Stop);
        if let Some(thread) = self
            .logger
            .thread
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take()
        {
            let _ = thread.join();
        }
    }
}
