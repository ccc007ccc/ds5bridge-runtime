//! The control socket: newline-delimited JSON over `AF_UNIX`.
//!
//! Two threads per client, not one. A client both asks questions and receives a
//! stream it never asked for again, and those have different clocks: a reader
//! blocked on the socket cannot also fire a timer. Splitting them means neither
//! has to poll the other, and a slow client backs up in its own channel instead
//! of anywhere that matters.
//!
//! Nothing here runs on the hot path. Every number a client sees is derived from
//! two telemetry snapshots, and a snapshot is a handful of relaxed atomic loads,
//! so ten clients subscribed at the cap cannot perturb the controller. That is
//! the property the whole telemetry design exists to give, and it is checked
//! rather than assumed: see the concurrency test at the bottom of this file.

use std::collections::VecDeque;
use std::fs::File;
use std::io::{ErrorKind, Read, Write};
use std::os::unix::fs::{FileTypeExt, MetadataExt, PermissionsExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::sync::Arc;
use std::time::{Duration, Instant};

use ds5_bridge::Supervisor;
use ds5_telemetry::Snapshot;
use rustix::fs::{flock, open, renameat_with, FlockOperation, Mode, OFlags, RenameFlags, CWD};
use rustix::net::sockopt::socket_peercred;

use crate::lifecycle::{Lifecycle, LoadPolicy};
use crate::message::{
    AudioStatus, ControllerStatus, Event, InputStatus, Request, Response, Status, Telemetry,
    DEFAULT_SUBSCRIBE_HZ, MAX_SUBSCRIBE_HZ,
};
use crate::settings;
use ds5_kernel_manager::transaction::CandidateSource;

/// Where the socket lives.
///
/// `/run` for the same reason the access module writes its udev rule there:
/// it is a tmpfs, so nothing here survives a reboot and a system update cannot
/// find anything of ours to revert. It also means the socket's absence is a
/// reliable signal that the daemon is not running, which a UI needs in order to
/// tell "stopped" from "wedged".
pub const SOCKET_DIR: &str = "/run/ds5bridge";
pub const SOCKET_PATH: &str = "/run/ds5bridge/control.sock";

/// How long a blocked thread waits before checking whether it should stop.
const SLICE: Duration = Duration::from_millis(100);

/// How often each client re-checks whether the status changed. Status is not
/// telemetry: it changes when a controller appears or the bridge is switched,
/// which is rare, so twice a second is responsive without being busy.
const STATUS_POLL: Duration = Duration::from_millis(500);

/// A line longer than this is a client that has lost the plot, not a request.
const MAX_LINE: usize = 64 * 1024;

/// The span each telemetry event describes.
///
/// Deliberately not "since the last event I sent". Differencing against the
/// previous event ties the averaging window to the subscription rate, so a
/// client asking for 30 Hz gets percentiles over a 33 ms window — a couple of
/// dozen samples — and a link quality that can never be decided. Asking more
/// often would make the numbers worse, which is backwards.
///
/// A sliding window fixes that: every client sees the same second of history no
/// matter how often it asks, and asking more often only makes the picture
/// smoother.
const TELEMETRY_WINDOW: Duration = Duration::from_secs(1);

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("cannot create {0}: {1}")]
    Directory(PathBuf, #[source] std::io::Error),
    #[error("cannot bind {0}: {1}")]
    Bind(PathBuf, #[source] std::io::Error),
    #[error("cannot set permissions on {0}: {1}")]
    Permissions(PathBuf, #[source] std::io::Error),
    #[error("another bridge daemon is already listening at {0}")]
    AlreadyRunning(PathBuf),
    #[error("refusing unsafe control-socket path {0}")]
    UnsafePath(PathBuf),
    #[error("cannot lock control-socket ownership at {0}: {1}")]
    Lock(PathBuf, #[source] std::io::Error),
}

type Result<T> = std::result::Result<T, Error>;

/// The uid that should be allowed to control the bridge.
///
/// The daemon runs as root but the person using the controller does not, so the
/// socket is handed to them. `SUDO_UID` is the direct answer when a user starts
/// the daemon themselves; under systemd there is no such hint, so the fallback
/// is the owner of a `/run/user/<uid>` directory, which exists exactly for
/// users with a live login session.
///
/// Returning `None` leaves the socket root-only, which is safe but means only
/// root can drive it. That is the right failure: a socket nobody expected to be
/// open is worse than one that needs sudo.
pub fn desktop_user() -> Option<u32> {
    if let Some(uid) = std::env::var("SUDO_UID").ok().and_then(|v| v.parse().ok()) {
        return Some(uid);
    }
    // logind's session files name the user actually at the machine, which a
    // lowest-uid guess does not: a backup account or an SSH login can own a
    // lower uid than the person holding the controller.
    if let Some(uid) = seated_session_uid() {
        return Some(uid);
    }
    let mut candidates: Vec<u32> = std::fs::read_dir("/run/user")
        .ok()?
        .filter_map(|entry| entry.ok())
        .filter_map(|entry| entry.file_name().to_str()?.parse::<u32>().ok())
        // Below 1000 are system users, which do not sit at the machine.
        .filter(|uid| *uid >= 1000)
        .collect();
    candidates.sort_unstable();
    candidates.first().copied()
}

/// The uid of an active seated logind session, if there is one.
///
/// Parsed from `/run/systemd/sessions/*` rather than asked over D-Bus, because
/// this runs before any bus connection exists and the files are the same
/// source logind itself serves. A seat plus ACTIVE=1 means a person at the
/// physical machine — the one whose controller this is.
fn seated_session_uid() -> Option<u32> {
    let entries = std::fs::read_dir("/run/systemd/sessions").ok()?;
    let mut best: Option<u32> = None;
    for entry in entries.flatten() {
        // .ref files are fdstore artefacts, not session records.
        if entry.path().extension().is_some() {
            continue;
        }
        let Ok(text) = std::fs::read_to_string(entry.path()) else {
            continue;
        };
        let mut uid = None;
        let mut active = false;
        let mut seated = false;
        for line in text.lines() {
            if let Some(value) = line.strip_prefix("UID=") {
                uid = value.parse::<u32>().ok();
            } else if line == "ACTIVE=1" {
                active = true;
            } else if let Some(value) = line.strip_prefix("SEAT=") {
                seated = !value.is_empty();
            }
        }
        match uid {
            Some(uid) if uid >= 1000 && active && seated => return Some(uid),
            Some(uid) if uid >= 1000 && active && best.is_none() => best = Some(uid),
            _ => {}
        }
    }
    best
}

/// A bound control socket.
pub struct ControlServer {
    listener: UnixListener,
    path: PathBuf,
    socket_device: u64,
    socket_inode: u64,
    owner: Option<u32>,
    service_uid: u32,
    _ownership_lock: File,
}

fn peer_is_authorized(uid: u32, service_uid: u32, owner: Option<u32>) -> bool {
    uid == service_uid || owner == Some(uid)
}

impl ControlServer {
    /// Bind the socket and give it to `owner`.
    ///
    /// A socket left behind by a daemon that was killed is removed rather than
    /// treated as an error: it is a dead file, binding is what proves whether
    /// anyone is really listening, and refusing to start because of it would
    /// mean one `SIGKILL` needs a manual repair.
    pub fn bind(path: &Path, owner: Option<u32>) -> Result<Self> {
        let parent = path
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
            .ok_or_else(|| Error::UnsafePath(path.to_owned()))?;
        std::fs::create_dir_all(parent)
            .map_err(|error| Error::Directory(parent.to_owned(), error))?;
        let parent_metadata = std::fs::symlink_metadata(parent)
            .map_err(|error| Error::Directory(parent.to_owned(), error))?;
        if !parent_metadata.is_dir()
            || parent_metadata.file_type().is_symlink()
            || parent_metadata.uid() != rustix::process::geteuid().as_raw()
            || parent_metadata.mode() & 0o022 != 0
        {
            return Err(Error::UnsafePath(parent.to_owned()));
        }

        let ownership_lock = acquire_socket_lock(path)?;
        remove_stale_socket(path)?;

        // Configure a private name first, then publish it in one rename. The
        // public path is therefore either absent or already mode/owner-correct;
        // clients never get a bind-before-chmod window, and every failure path
        // below can clean up without disturbing another daemon's socket.
        let pending = pending_socket_path(path)?;
        let mut pending_guard = PendingSocket::new(pending.clone());
        let listener =
            UnixListener::bind(&pending).map_err(|error| Error::Bind(pending.clone(), error))?;
        // Non-blocking so the accept loop can notice a shutdown; accepting is
        // not on any path where a syscall's cost matters.
        listener
            .set_nonblocking(true)
            .map_err(|error| Error::Bind(path.to_owned(), error))?;

        let metadata = std::fs::symlink_metadata(&pending)
            .map_err(|error| Error::Bind(pending.clone(), error))?;
        if !metadata.file_type().is_socket() {
            return Err(Error::UnsafePath(pending));
        }

        // 0600 and owned by the desktop user: anything that can open this can
        // start and stop the bridge, so it goes to the one account that is
        // meant to. No group is created, because creating one would be a
        // persistent change to a system this design otherwise leaves untouched.
        std::fs::set_permissions(&pending, std::fs::Permissions::from_mode(0o600))
            .map_err(|error| Error::Permissions(pending.clone(), error))?;
        if let Some(uid) = owner {
            std::os::unix::fs::chown(&pending, Some(uid), None)
                .map_err(|error| Error::Permissions(pending.clone(), error))?;
        }

        renameat_with(CWD, &pending, CWD, path, RenameFlags::NOREPLACE)
            .map_err(|error| Error::Bind(path.to_owned(), error.into()))?;
        pending_guard.disarm();

        Ok(ControlServer {
            listener,
            path: path.to_owned(),
            socket_device: metadata.dev(),
            socket_inode: metadata.ino(),
            owner,
            service_uid: rustix::process::geteuid().as_raw(),
            _ownership_lock: ownership_lock,
        })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Accept clients until `stop` is set.
    pub fn serve(
        &self,
        supervisor: Arc<Supervisor>,
        lifecycle: Arc<Lifecycle>,
        stop: Arc<AtomicBool>,
    ) {
        let mut clients = Vec::new();
        while !stop.load(Ordering::Relaxed) {
            match self.listener.accept() {
                Ok((stream, _)) => {
                    let authorized = socket_peercred(&stream).is_ok_and(|credentials| {
                        peer_is_authorized(credentials.uid.as_raw(), self.service_uid, self.owner)
                    });
                    if !authorized {
                        let _ = stream.shutdown(std::net::Shutdown::Both);
                        continue;
                    }
                    let supervisor = Arc::clone(&supervisor);
                    let lifecycle = Arc::clone(&lifecycle);
                    let stop = Arc::clone(&stop);
                    clients.push(std::thread::spawn(move || {
                        serve_client(stream, supervisor, lifecycle, stop)
                    }));
                }
                Err(error) if error.kind() == ErrorKind::WouldBlock => {
                    std::thread::sleep(SLICE);
                }
                // A client that vanished between connect and accept, or a
                // transient refusal. Neither is a reason to stop serving.
                Err(_) => std::thread::sleep(SLICE),
            }
            // Threads for clients that have gone are reaped as we go, so a UI
            // opening and closing all afternoon does not accumulate handles.
            clients.retain(|handle| !handle.is_finished());
        }
        for handle in clients {
            let _ = handle.join();
        }
    }
}

struct PendingSocket {
    path: PathBuf,
    armed: bool,
}

impl PendingSocket {
    fn new(path: PathBuf) -> Self {
        Self { path, armed: true }
    }

    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for PendingSocket {
    fn drop(&mut self) {
        if self.armed {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

fn pending_socket_path(path: &Path) -> Result<PathBuf> {
    static NEXT_PENDING: AtomicU64 = AtomicU64::new(1);

    let parent = path
        .parent()
        .ok_or_else(|| Error::UnsafePath(path.to_owned()))?;
    let epoch = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    for _ in 0..8 {
        let sequence = NEXT_PENDING.fetch_add(1, Ordering::Relaxed);
        let pending = parent.join(format!(
            ".ds5bridge-{}-{epoch}-{sequence}.sock",
            std::process::id()
        ));
        match std::fs::symlink_metadata(&pending) {
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(pending),
            Ok(_) => continue,
            Err(error) => return Err(Error::Bind(pending, error)),
        }
    }
    Err(Error::UnsafePath(parent.to_owned()))
}

impl Drop for ControlServer {
    fn drop(&mut self) {
        // So the socket's presence keeps meaning "a daemon is listening".
        let ours = std::fs::symlink_metadata(&self.path).is_ok_and(|metadata| {
            metadata.file_type().is_socket()
                && metadata.dev() == self.socket_device
                && metadata.ino() == self.socket_inode
        });
        if ours {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

fn acquire_socket_lock(path: &Path) -> Result<File> {
    let parent = path
        .parent()
        .ok_or_else(|| Error::UnsafePath(path.to_owned()))?;
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| Error::UnsafePath(path.to_owned()))?;
    let lock_path = parent.join(format!(".{name}.lock"));
    let descriptor = open(
        &lock_path,
        OFlags::RDWR | OFlags::CREATE | OFlags::CLOEXEC | OFlags::NOFOLLOW,
        Mode::from_raw_mode(0o600),
    )
    .map_err(|error| Error::Lock(lock_path.clone(), error.into()))?;
    let file = File::from(descriptor);
    let metadata = file
        .metadata()
        .map_err(|error| Error::Lock(lock_path.clone(), error))?;
    if !metadata.is_file() || metadata.nlink() != 1 || metadata.mode() & 0o077 != 0 {
        return Err(Error::UnsafePath(lock_path));
    }
    flock(&file, FlockOperation::NonBlockingLockExclusive)
        .map_err(|error| Error::Lock(lock_path, error.into()))?;
    Ok(file)
}

fn remove_stale_socket(path: &Path) -> Result<()> {
    let metadata = match std::fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(Error::Bind(path.to_owned(), error)),
    };
    if !metadata.file_type().is_socket() {
        return Err(Error::UnsafePath(path.to_owned()));
    }

    match UnixStream::connect(path) {
        Ok(stream) => {
            drop(stream);
            return Err(Error::AlreadyRunning(path.to_owned()));
        }
        Err(error)
            if matches!(
                error.kind(),
                ErrorKind::ConnectionRefused | ErrorKind::NotFound
            ) => {}
        Err(error) => return Err(Error::Bind(path.to_owned(), error)),
    }

    // Do not unlink an object that changed between the probe and cleanup.
    match std::fs::symlink_metadata(path) {
        Ok(current)
            if current.file_type().is_socket()
                && current.dev() == metadata.dev()
                && current.ino() == metadata.ino() =>
        {
            std::fs::remove_file(path).map_err(|error| Error::Bind(path.to_owned(), error))
        }
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(()),
        Ok(_) => Err(Error::UnsafePath(path.to_owned())),
        Err(error) => Err(Error::Bind(path.to_owned(), error)),
    }
}

/// One connection: a reader on this thread, a writer on another.
fn serve_client(
    stream: UnixStream,
    supervisor: Arc<Supervisor>,
    lifecycle: Arc<Lifecycle>,
    stop: Arc<AtomicBool>,
) {
    let Ok(write_half) = stream.try_clone() else {
        return;
    };
    // A read timeout is what lets the reader notice a shutdown between requests
    // from a client that is simply idle, which is the normal state of a UI.
    let _ = stream.set_read_timeout(Some(SLICE));
    // The write timeout is not symmetry, it is what makes shutdown reliable. A
    // subscribed client that stops reading — SIGSTOPped, frozen, swapped out —
    // fills the socket buffer within seconds, and an untimed write_all would
    // then block forever with no opportunity to see the stop flag. The join
    // chain above it (reader joins writer, serve joins reader, main joins
    // serve) would hang all the way up, and the one thing that must always
    // happen — releasing the claim — would not.
    let _ = write_half.set_write_timeout(Some(SLICE));

    let subscription = Arc::new(AtomicU32::new(0));
    let (outgoing, incoming) = mpsc::channel::<Vec<u8>>();

    let writer = {
        let supervisor = Arc::clone(&supervisor);
        let lifecycle = Arc::clone(&lifecycle);
        let subscription = Arc::clone(&subscription);
        let stop = Arc::clone(&stop);
        std::thread::spawn(move || {
            push_loop(
                write_half,
                incoming,
                supervisor,
                lifecycle,
                subscription,
                stop,
            )
        })
    };

    // Kept so the reader can slam the socket shut when it exits: shutdown on
    // any clone unblocks a writer stuck mid-write at once, instead of leaving
    // it to notice on its next timeout.
    let reaper = stream.try_clone().ok();

    let mut lines = Lines::new(stream);
    while !stop.load(Ordering::Relaxed) {
        match lines.next_line() {
            Ok(Some(line)) => {
                if line.trim().is_empty() {
                    continue;
                }
                if let Some(reply) = handle(&line, &supervisor, &lifecycle, &subscription) {
                    if outgoing.send(reply).is_err() {
                        break;
                    }
                }
            }
            // Idle, or a partial line still arriving. Neither is an event.
            Ok(None) => {}
            // EOF or a broken connection: the client is gone.
            Err(_) => break,
        }
    }

    // Dropping the sender is how the writer is told the client has gone, and
    // the shutdown is what makes it hear that even from inside a stalled write.
    drop(outgoing);
    if let Some(socket) = reaper {
        let _ = socket.shutdown(std::net::Shutdown::Both);
    }
    let _ = writer.join();
}

/// How many consecutive timed-out writes to tolerate before declaring the
/// client dead: one SLICE each, so about two seconds of a full socket buffer.
///
/// The daemon serves at most a handful of local UIs; a client that has not
/// drained a few kilobytes in two seconds is frozen, and dropping it is
/// strictly better than pacing the writer thread to its corpse.
const WRITE_PATIENCE: u32 = 20;

/// Write the whole buffer through a socket that has a write timeout.
///
/// Returns false when the client should be dropped — a hard error, daemon
/// shutdown, or a socket that stayed full past WRITE_PATIENCE. A partial line
/// followed by disconnection is fine; a writer that cannot be interrupted is
/// what this exists to prevent.
fn write_fully(stream: &mut UnixStream, bytes: &[u8], stop: &AtomicBool) -> bool {
    let mut written = 0usize;
    let mut stalls = 0u32;
    while written < bytes.len() {
        if stop.load(Ordering::Relaxed) {
            return false;
        }
        match stream.write(&bytes[written..]) {
            Ok(0) => return false,
            Ok(count) => {
                written += count;
                stalls = 0;
            }
            Err(error)
                if matches!(
                    error.kind(),
                    ErrorKind::WouldBlock | ErrorKind::TimedOut | ErrorKind::Interrupted
                ) =>
            {
                stalls += 1;
                if stalls > WRITE_PATIENCE {
                    return false;
                }
            }
            Err(_) => return false,
        }
    }
    true
}

/// The status message, assembled the same way for every path that sends one.
fn status_of(supervisor: &Supervisor, lifecycle: &Lifecycle) -> Status {
    let state = supervisor.state();
    let uptime = supervisor.uptime().map(|value| value.as_millis() as u64);
    let input = InputStatus::from_mode(supervisor.hid_poll_mode());
    let audio_state = supervisor.audio_state();
    let controller =
        ControllerStatus::from_state(&audio_state, supervisor.idle_disconnect_minutes());
    let audio = AudioStatus::from_state(&audio_state);
    let system = lifecycle.status(supervisor.is_bridged());
    Status::from_state(&state, uptime, input, controller, audio, system)
}

fn optional_bool(
    params: &serde_json::Value,
    key: &str,
) -> std::result::Result<Option<bool>, String> {
    match params.get(key) {
        None => Ok(None),
        Some(value) => value
            .as_bool()
            .map(Some)
            .ok_or_else(|| format!("{key} must be a boolean")),
    }
}

fn optional_choice<T: std::str::FromStr>(
    params: &serde_json::Value,
    key: &str,
    choices: &str,
) -> std::result::Result<Option<T>, String> {
    match params.get(key) {
        None => Ok(None),
        Some(value) => value
            .as_str()
            .and_then(|value| value.parse::<T>().ok())
            .map(Some)
            .ok_or_else(|| format!("{key} must be one of {choices}")),
    }
}

/// Answer one request. `None` means the client asked not to be answered.
fn handle(
    line: &str,
    supervisor: &Arc<Supervisor>,
    lifecycle: &Arc<Lifecycle>,
    subscription: &AtomicU32,
) -> Option<Vec<u8>> {
    let request: Request = match serde_json::from_str(line) {
        Ok(request) => request,
        Err(error) => {
            // Without an id there is nothing to answer, but a malformed line is
            // worth telling the client about, so it is reported as id 0.
            return Some(encode(&Response::failed(
                0,
                "bad_request",
                format!("not a request: {error}"),
            )));
        }
    };
    let id = request.id;

    let response = match request.method.as_str() {
        "status" => serde_json::to_value(status_of(supervisor, lifecycle))
            .map(|value| Response::ok(id.unwrap_or(0), value))
            .unwrap_or_else(|error| {
                Response::failed(id.unwrap_or(0), "internal", error.to_string())
            }),
        "settings.reset" => {
            let Some(scope) = request.params.get("scope").and_then(|value| value.as_str()) else {
                return id.map(|id| {
                    encode(&Response::failed(
                        id,
                        "bad_request",
                        "settings.reset requires scope input, audio or system",
                    ))
                });
            };
            match scope {
                "input" => match settings::reset_input(supervisor) {
                    Ok(()) => serde_json::to_value(status_of(supervisor, lifecycle))
                        .map(|value| Response::ok(id.unwrap_or(0), value))
                        .unwrap_or_else(|error| {
                            Response::failed(id.unwrap_or(0), "internal", error.to_string())
                        }),
                    Err(error) => {
                        Response::failed(id.unwrap_or(0), code_for(&error), error.to_string())
                    }
                },
                "audio" => {
                    settings::reset_audio(supervisor);
                    serde_json::to_value(status_of(supervisor, lifecycle))
                        .map(|value| Response::ok(id.unwrap_or(0), value))
                        .unwrap_or_else(|error| {
                            Response::failed(id.unwrap_or(0), "internal", error.to_string())
                        })
                }
                "system" => match lifecycle.set_load_policy(LoadPolicy::Startup) {
                    Ok(()) => serde_json::to_value(status_of(supervisor, lifecycle))
                        .map(|value| Response::ok(id.unwrap_or(0), value))
                        .unwrap_or_else(|error| {
                            Response::failed(id.unwrap_or(0), "internal", error.to_string())
                        }),
                    Err(error) => {
                        Response::failed(id.unwrap_or(0), error.code(), error.to_string())
                    }
                },
                _ => Response::failed(
                    id.unwrap_or(0),
                    "bad_request",
                    "settings.reset scope must be input, audio or system",
                ),
            }
        }
        "input.poll" => {
            let Some(mode) = request
                .params
                .get("mode")
                .and_then(|value| value.as_str())
                .and_then(|value| value.parse::<ds5_bridge::HidPollMode>().ok())
            else {
                return id.map(|id| {
                    encode(&Response::failed(
                        id,
                        "bad_request",
                        "input.poll requires mode 250, 500 or realtime",
                    ))
                });
            };
            match supervisor.set_hid_poll_mode(mode) {
                Ok(()) => serde_json::to_value(status_of(supervisor, lifecycle))
                    .map(|value| Response::ok(id.unwrap_or(0), value))
                    .unwrap_or_else(|error| {
                        Response::failed(id.unwrap_or(0), "internal", error.to_string())
                    }),
                Err(error) => {
                    Response::failed(id.unwrap_or(0), code_for(&error), error.to_string())
                }
            }
        }
        "audio.set" => {
            let parsed = (|| {
                Ok::<_, String>((
                    optional_choice::<ds5_bridge::AudioOutputRoute>(
                        &request.params,
                        "output_route",
                        "auto, builtin, headset or off",
                    )?,
                    optional_bool(&request.params, "haptics")?,
                    optional_bool(&request.params, "mic")?,
                    optional_choice::<ds5_bridge::MicrophoneSource>(
                        &request.params,
                        "microphone_source",
                        "auto, builtin, headset or off",
                    )?,
                ))
            })();
            match parsed {
                Ok((output_route, haptics, mic, microphone_source)) => {
                    supervisor.set_audio(output_route, haptics, mic, microphone_source);
                    serde_json::to_value(status_of(supervisor, lifecycle))
                        .map(|value| Response::ok(id.unwrap_or(0), value))
                        .unwrap_or_else(|error| {
                            Response::failed(id.unwrap_or(0), "internal", error.to_string())
                        })
                }
                Err(error) => Response::failed(id.unwrap_or(0), "bad_request", error),
            }
        }
        "controller.tuning" => {
            let current = supervisor.audio_state();
            let speaker_gain = request
                .params
                .get("speaker_hardware_gain")
                .map(|value| value.as_u64().and_then(|value| u8::try_from(value).ok()))
                .unwrap_or(Some(current.speaker_hardware_gain));
            let rumble_adjustment = request
                .params
                .get("rumble_intensity_adjustment")
                .map(|value| value.as_i64().and_then(|value| i8::try_from(value).ok()))
                .unwrap_or(Some(current.rumble_intensity_adjustment));
            let haptics_adjustment = request
                .params
                .get("haptics_intensity_adjustment")
                .map(|value| value.as_i64().and_then(|value| i8::try_from(value).ok()))
                .unwrap_or(Some(current.haptics_intensity_adjustment));
            let trigger_adjustment = request
                .params
                .get("trigger_intensity_adjustment")
                .map(|value| value.as_i64().and_then(|value| i8::try_from(value).ok()))
                .unwrap_or(Some(current.trigger_intensity_adjustment));
            match (
                speaker_gain,
                rumble_adjustment,
                haptics_adjustment,
                trigger_adjustment,
            ) {
                (
                    Some(speaker_gain),
                    Some(rumble_adjustment),
                    Some(haptics_adjustment),
                    Some(trigger_adjustment),
                )
                    if speaker_gain <= ds5_bridge::MAX_SPEAKER_HARDWARE_GAIN
                        && (ds5_bridge::MIN_FEEDBACK_INTENSITY_ADJUSTMENT
                            ..=ds5_bridge::MAX_FEEDBACK_INTENSITY_ADJUSTMENT)
                            .contains(&rumble_adjustment)
                        && (ds5_bridge::MIN_FEEDBACK_INTENSITY_ADJUSTMENT
                            ..=ds5_bridge::MAX_FEEDBACK_INTENSITY_ADJUSTMENT)
                            .contains(&haptics_adjustment)
                        && (ds5_bridge::MIN_FEEDBACK_INTENSITY_ADJUSTMENT
                            ..=ds5_bridge::MAX_FEEDBACK_INTENSITY_ADJUSTMENT)
                            .contains(&trigger_adjustment) =>
                {
                    supervisor.set_controller_tuning(
                        speaker_gain,
                        rumble_adjustment,
                        haptics_adjustment,
                        trigger_adjustment,
                    );
                    serde_json::to_value(status_of(supervisor, lifecycle))
                        .map(|value| Response::ok(id.unwrap_or(0), value))
                        .unwrap_or_else(|error| {
                            Response::failed(id.unwrap_or(0), "internal", error.to_string())
                        })
                }
                _ => Response::failed(
                    id.unwrap_or(0),
                    "bad_request",
                    format!(
                        "speaker_hardware_gain must be 0..={} and feedback adjustments must be {}..={}",
                        ds5_bridge::MAX_SPEAKER_HARDWARE_GAIN,
                        ds5_bridge::MIN_FEEDBACK_INTENSITY_ADJUSTMENT,
                        ds5_bridge::MAX_FEEDBACK_INTENSITY_ADJUSTMENT
                    ),
                ),
            }
        }
        "controller.idle_disconnect" => {
            let Some(minutes) = request
                .params
                .get("minutes")
                .and_then(|value| value.as_u64())
                .and_then(|value| u16::try_from(value).ok())
            else {
                return id.map(|id| {
                    encode(&Response::failed(
                        id,
                        "bad_request",
                        "controller.idle_disconnect requires integer minutes",
                    ))
                });
            };
            if minutes > ds5_bridge::MAX_IDLE_DISCONNECT_MINUTES {
                Response::failed(
                    id.unwrap_or(0),
                    "bad_request",
                    format!(
                        "minutes must be {}..={}",
                        ds5_bridge::MIN_IDLE_DISCONNECT_MINUTES,
                        ds5_bridge::MAX_IDLE_DISCONNECT_MINUTES
                    ),
                )
            } else {
                supervisor.set_idle_disconnect_minutes(minutes);
                serde_json::to_value(status_of(supervisor, lifecycle))
                    .map(|value| Response::ok(id.unwrap_or(0), value))
                    .unwrap_or_else(|error| {
                        Response::failed(id.unwrap_or(0), "internal", error.to_string())
                    })
            }
        }
        // The buffer depth is the one audio setting with no correct value, so
        // it is tuned by ear — and tuning by ear needs the sound not to stop.
        // Applied to the running transmitter, no restart.
        "audio.buffer" => {
            let len = request
                .params
                .get("len")
                .and_then(|value| value.as_u64())
                .unwrap_or(u64::from(supervisor.audio_buffer()));
            let len = len.clamp(
                u64::from(ds5_bridge::MIN_AUDIO_BUFFER_LEN),
                u64::from(ds5_bridge::MAX_AUDIO_BUFFER_LEN),
            ) as u8;
            supervisor.set_audio_buffer(len);
            Response::ok(id.unwrap_or(0), serde_json::json!({ "len": len }))
        }
        "audio.pace" => {
            let micros = request
                .params
                .get("interval_us")
                .and_then(|value| value.as_u64())
                .unwrap_or(u64::from(supervisor.audio_interval()));
            let micros = micros.clamp(
                u64::from(ds5_bridge::MIN_AUDIO_INTERVAL_US),
                u64::from(ds5_bridge::MAX_AUDIO_INTERVAL_US),
            ) as u32;
            supervisor.set_audio_interval(micros);
            Response::ok(
                id.unwrap_or(0),
                serde_json::json!({ "interval_us": micros }),
            )
        }
        // DS5Bridge-owned channel calibration. It is intentionally separate
        // from the native UAC mixer controls and defaults to exact unity.
        "audio.trim" => {
            let mut trim = if request
                .params
                .get("reset")
                .and_then(|value| value.as_bool())
                .unwrap_or(false)
            {
                ds5_bridge::AudioTrim::UNITY
            } else {
                supervisor.audio_trim()
            };
            let mut invalid = None;
            let mut read = |key: &'static str, target: &mut i16| {
                let Some(value) = request.params.get(key) else {
                    return;
                };
                match value.as_i64().and_then(|value| i16::try_from(value).ok()) {
                    Some(value) => *target = value,
                    None => invalid = Some(key),
                }
            };
            read("speaker_left_mb", &mut trim.speaker_left_mb);
            read("speaker_right_mb", &mut trim.speaker_right_mb);
            read("haptics_left_mb", &mut trim.haptics_left_mb);
            read("haptics_right_mb", &mut trim.haptics_right_mb);
            read("microphone_mb", &mut trim.microphone_mb);
            if let Some(key) = invalid {
                Response::failed(
                    id.unwrap_or(0),
                    "bad_request",
                    format!("audio trim field {key} must be a 16-bit integer millibel value"),
                )
            } else {
                supervisor.set_audio_trim(trim);
                serde_json::to_value(status_of(supervisor, lifecycle))
                    .map(|value| Response::ok(id.unwrap_or(0), value))
                    .unwrap_or_else(|error| {
                        Response::failed(id.unwrap_or(0), "internal", error.to_string())
                    })
            }
        }
        // A tone the player can hear and a rumble they can feel, both driven
        // from inside the daemon. The tone bypasses host USB playback on
        // purpose, so it separates that path from the codec and radio path.
        "audio.test" => {
            let ms = |key: &str, default: u32| {
                request
                    .params
                    .get(key)
                    .and_then(|value| value.as_u64())
                    .map(|value| value.min(30_000) as u32)
                    .unwrap_or(default)
            };
            let tone = request
                .params
                .get("tone")
                .and_then(|v| v.as_bool())
                .unwrap_or(true)
                .then(|| ms("tone_ms", 3_000));
            let rumble = request
                .params
                .get("rumble")
                .and_then(|v| v.as_bool())
                .unwrap_or(false)
                .then(|| ms("rumble_ms", 1_000));
            let strength = request
                .params
                .get("strength")
                .and_then(|v| v.as_u64())
                .unwrap_or(160)
                .min(255) as u8;
            if supervisor.self_test(tone, rumble, strength) {
                Response::ok(
                    id.unwrap_or(0),
                    serde_json::json!({ "tone_ms": tone, "rumble_ms": rumble }),
                )
            } else {
                Response::failed(
                    id.unwrap_or(0),
                    "not_bridged",
                    "no controller is bridged, so there is nothing to test",
                )
            }
        }
        "subscribe" => {
            let asked = request
                .params
                .get("hz")
                .and_then(|value| value.as_u64())
                .unwrap_or(DEFAULT_SUBSCRIBE_HZ as u64);
            let applied = (asked.max(1) as u32).min(MAX_SUBSCRIBE_HZ);
            subscription.store(applied, Ordering::Relaxed);
            Response::ok(
                id.unwrap_or(0),
                serde_json::json!({
                    "hz": applied,
                    // Said plainly rather than silently honoured, so a front end
                    // asking for more than it can have finds out.
                    "capped": applied as u64 != asked,
                    "max_hz": MAX_SUBSCRIBE_HZ,
                }),
            )
        }
        "unsubscribe" => {
            subscription.store(0, Ordering::Relaxed);
            Response::ok(id.unwrap_or(0), serde_json::json!({"hz": 0}))
        }
        "system.refresh_platform" => match lifecycle.refresh_platform_only() {
            Ok(()) => serde_json::to_value(status_of(supervisor, lifecycle))
                .map(|value| Response::ok(id.unwrap_or(0), value))
                .unwrap_or_else(|error| {
                    Response::failed(id.unwrap_or(0), "internal", error.to_string())
                }),
            Err(error) => Response::failed(id.unwrap_or(0), error.code(), error.to_string()),
        },
        "system.refresh" => match lifecycle.start_refresh_system() {
            Ok(receipt) => serde_json::to_value(receipt)
                .map(|value| Response::ok(id.unwrap_or(0), value))
                .unwrap_or_else(|error| {
                    Response::failed(id.unwrap_or(0), "internal", error.to_string())
                }),
            Err(error) => Response::failed(id.unwrap_or(0), error.code(), error.to_string()),
        },
        "system.load_policy" => {
            let Some(policy) = request
                .params
                .get("policy")
                .and_then(|value| value.as_str())
                .and_then(|value| value.parse::<LoadPolicy>().ok())
            else {
                return id.map(|id| {
                    encode(&Response::failed(
                        id,
                        "bad_request",
                        "system.load_policy requires startup, controller or manual",
                    ))
                });
            };
            match lifecycle.set_load_policy(policy) {
                Ok(()) => serde_json::to_value(status_of(supervisor, lifecycle))
                    .map(|value| Response::ok(id.unwrap_or(0), value))
                    .unwrap_or_else(|error| {
                        Response::failed(id.unwrap_or(0), "internal", error.to_string())
                    }),
                Err(error) => Response::failed(id.unwrap_or(0), error.code(), error.to_string()),
            }
        }
        "system.developer_mode" => {
            let Some(enabled) = request
                .params
                .get("enabled")
                .and_then(|value| value.as_bool())
            else {
                return id.map(|id| {
                    encode(&Response::failed(
                        id,
                        "bad_request",
                        "system.developer_mode requires a boolean enabled value",
                    ))
                });
            };
            match lifecycle.set_developer_mode(enabled) {
                Ok(()) => serde_json::to_value(status_of(supervisor, lifecycle))
                    .map(|value| Response::ok(id.unwrap_or(0), value))
                    .unwrap_or_else(|error| {
                        Response::failed(id.unwrap_or(0), "internal", error.to_string())
                    }),
                Err(error) => Response::failed(id.unwrap_or(0), error.code(), error.to_string()),
            }
        }
        "system.load" => match lifecycle.start_load_kernel(CandidateSource::Selected) {
            Ok(receipt) => serde_json::to_value(receipt)
                .map(|value| Response::ok(id.unwrap_or(0), value))
                .unwrap_or_else(|error| {
                    Response::failed(id.unwrap_or(0), "internal", error.to_string())
                }),
            Err(error) => Response::failed(id.unwrap_or(0), error.code(), error.to_string()),
        },
        "system.install" => match lifecycle.start_install_prebuilt() {
            Ok(receipt) => serde_json::to_value(receipt)
                .map(|value| Response::ok(id.unwrap_or(0), value))
                .unwrap_or_else(|error| {
                    Response::failed(id.unwrap_or(0), "internal", error.to_string())
                }),
            Err(error) => Response::failed(id.unwrap_or(0), error.code(), error.to_string()),
        },
        "system.build_local" => match lifecycle.start_build_local() {
            Ok(receipt) => serde_json::to_value(receipt)
                .map(|value| Response::ok(id.unwrap_or(0), value))
                .unwrap_or_else(|error| {
                    Response::failed(id.unwrap_or(0), "internal", error.to_string())
                }),
            Err(error) => Response::failed(id.unwrap_or(0), error.code(), error.to_string()),
        },
        "system.update" => {
            let Some(source) = request
                .params
                .get("source")
                .and_then(|value| value.as_str())
            else {
                return id.map(|id| {
                    encode(&Response::failed(
                        id,
                        "bad_request",
                        "system.update requires source local or network",
                    ))
                });
            };
            let result = match source {
                "local" => lifecycle.start_update_local(Arc::clone(supervisor)),
                "network" => lifecycle.start_update_prebuilt(Arc::clone(supervisor)),
                _ => {
                    return id.map(|id| {
                        encode(&Response::failed(
                            id,
                            "bad_request",
                            "system.update requires source local or network",
                        ))
                    });
                }
            };
            match result {
                Ok(receipt) => serde_json::to_value(receipt)
                    .map(|value| Response::ok(id.unwrap_or(0), value))
                    .unwrap_or_else(|error| {
                        Response::failed(id.unwrap_or(0), "internal", error.to_string())
                    }),
                Err(error) => Response::failed(id.unwrap_or(0), error.code(), error.to_string()),
            }
        }
        "system.unload" => match lifecycle.start_unload_kernel(Arc::clone(supervisor)) {
            Ok(receipt) => serde_json::to_value(receipt)
                .map(|value| Response::ok(id.unwrap_or(0), value))
                .unwrap_or_else(|error| {
                    Response::failed(id.unwrap_or(0), "internal", error.to_string())
                }),
            Err(error) => Response::failed(id.unwrap_or(0), error.code(), error.to_string()),
        },
        "system.remove" => match lifecycle.start_remove_kernel(Arc::clone(supervisor)) {
            Ok(receipt) => serde_json::to_value(receipt)
                .map(|value| Response::ok(id.unwrap_or(0), value))
                .unwrap_or_else(|error| {
                    Response::failed(id.unwrap_or(0), "internal", error.to_string())
                }),
            Err(error) => Response::failed(id.unwrap_or(0), error.code(), error.to_string()),
        },
        #[cfg(test)]
        "test.lifecycle_progress" => match lifecycle.run_progress_probe_for_test() {
            Ok(()) => serde_json::to_value(status_of(supervisor, lifecycle))
                .map(|value| Response::ok(id.unwrap_or(0), value))
                .unwrap_or_else(|error| {
                    Response::failed(id.unwrap_or(0), "internal", error.to_string())
                }),
            Err(error) => Response::failed(id.unwrap_or(0), error.code(), error.to_string()),
        },
        "bridge.start" => match lifecycle.start_bridge(supervisor) {
            Ok(_) => serde_json::to_value(status_of(supervisor, lifecycle))
                .map(|value| Response::ok(id.unwrap_or(0), value))
                .unwrap_or_else(|error| {
                    Response::failed(id.unwrap_or(0), "internal", error.to_string())
                }),
            Err(error) => Response::failed(id.unwrap_or(0), error.code(), error.to_string()),
        },
        "bridge.stop" => match supervisor.stop() {
            Ok(was_running) => serde_json::to_value(status_of(supervisor, lifecycle))
                .map(|mut value| {
                    if let Some(object) = value.as_object_mut() {
                        object.insert("was_running".into(), was_running.into());
                    }
                    Response::ok(id.unwrap_or(0), value)
                })
                .unwrap_or_else(|error| {
                    Response::failed(id.unwrap_or(0), "internal", error.to_string())
                }),
            Err(error) => Response::failed(id.unwrap_or(0), code_for(&error), error.to_string()),
        },
        other => Response::failed(
            id.unwrap_or(0),
            "unknown_method",
            format!("no method named {other}"),
        ),
    };

    // A request with no id is a notification: it still runs, but the client has
    // said it is not listening for an answer.
    id.map(|_| encode(&response))
}

fn code_for(error: &ds5_bridge::Error) -> &'static str {
    if error.is_cleanup_failure() {
        return "blocked";
    }
    match error {
        ds5_bridge::Error::NoController => "no_controller",
        ds5_bridge::Error::MultipleControllers(_) => "blocked",
        ds5_bridge::Error::Busy => "busy",
        ds5_bridge::Error::Access(_) => "blocked",
        ds5_bridge::Error::Native(ds5_bridge::native::session::Error::NoController) => {
            "no_controller"
        }
        ds5_bridge::Error::Native(ds5_bridge::native::session::Error::MultipleControllers(_)) => {
            "blocked"
        }
        _ => "internal",
    }
}

/// The writer half: answers queued by the reader, plus whatever this client
/// subscribed to.
fn push_loop(
    mut stream: UnixStream,
    incoming: Receiver<Vec<u8>>,
    supervisor: Arc<Supervisor>,
    lifecycle: Arc<Lifecycle>,
    subscription: Arc<AtomicU32>,
    stop: Arc<AtomicBool>,
) {
    let started = Instant::now();
    // Snapshots kept just long enough to difference against one a full window
    // ago. Bounded by the window and the rate cap, so at most a few dozen.
    let mut history: VecDeque<(Instant, Snapshot)> = VecDeque::new();
    history.push_back((started, supervisor.metrics().snapshot(0)));
    let mut next_telemetry = Instant::now();
    let mut next_status = Instant::now();
    let mut last_status: Option<Vec<u8>> = None;

    while !stop.load(Ordering::Relaxed) {
        let hz = subscription.load(Ordering::Relaxed);
        let now = Instant::now();
        let until = if hz == 0 {
            next_status
        } else {
            next_telemetry.min(next_status)
        };
        let wait = until.saturating_duration_since(now).min(SLICE);

        match incoming.recv_timeout(wait) {
            Ok(bytes) => {
                if !write_fully(&mut stream, &bytes, &stop) {
                    return;
                }
            }
            Err(RecvTimeoutError::Timeout) => {}
            // The reader dropped its sender: the client is gone.
            Err(RecvTimeoutError::Disconnected) => return,
        }

        let now = Instant::now();
        if hz != 0 && now >= next_telemetry {
            next_telemetry = now + Duration::from_micros(1_000_000 / hz.max(1) as u64);
            let snapshot = supervisor
                .metrics()
                .snapshot(started.elapsed().as_nanos() as u64);

            // Keep one sample older than the window so the difference always
            // spans a full window once the connection is old enough; before
            // that it spans everything there is, which is the honest answer.
            while history.len() > 1 && now.duration_since(history[1].0) >= TELEMETRY_WINDOW {
                history.pop_front();
            }
            let telemetry = Telemetry::between(&snapshot, &history[0].1);
            history.push_back((now, snapshot));

            if let Ok(data) = serde_json::to_value(telemetry) {
                if !write_fully(&mut stream, &encode(&Event::new("telemetry", data)), &stop) {
                    return;
                }
            }
        }

        if now >= next_status {
            next_status = now + STATUS_POLL;
            if let Ok(data) = serde_json::to_value(status_of(&supervisor, &lifecycle)) {
                // Uptime changes every tick and would make every status look
                // new, so the comparison ignores it: what matters is whether the
                // user's situation changed.
                let mut comparable = data.clone();
                if let Some(object) = comparable.as_object_mut() {
                    object.remove("uptime_ms");
                }
                let fingerprint = comparable.to_string().into_bytes();
                if last_status.as_deref() != Some(fingerprint.as_slice()) {
                    last_status = Some(fingerprint);
                    if !write_fully(&mut stream, &encode(&Event::new("status", data)), &stop) {
                        return;
                    }
                }
            }
        }
    }
}

fn encode<T: serde::Serialize>(value: &T) -> Vec<u8> {
    let mut bytes = serde_json::to_vec(value).unwrap_or_else(|_| b"{}".to_vec());
    bytes.push(b'\n');
    bytes
}

/// Newline-delimited reading over a socket that times out.
///
/// `BufRead::read_line` cannot be used here: a timeout mid-line surfaces as an
/// error and the bytes already consumed are lost, so a request split across two
/// packets would be silently corrupted. Keeping the partial line explicitly
/// makes the timeout a non-event, which is what it is.
struct Lines {
    stream: UnixStream,
    pending: Vec<u8>,
    chunk: [u8; 4096],
}

impl Lines {
    fn new(stream: UnixStream) -> Self {
        Lines {
            stream,
            pending: Vec::new(),
            chunk: [0u8; 4096],
        }
    }

    /// `Ok(None)` means nothing complete yet; `Err` means the client is gone.
    fn next_line(&mut self) -> std::io::Result<Option<String>> {
        loop {
            if let Some(position) = self.pending.iter().position(|byte| *byte == b'\n') {
                let line: Vec<u8> = self.pending.drain(..=position).collect();
                return Ok(Some(String::from_utf8_lossy(&line).into_owned()));
            }
            if self.pending.len() > MAX_LINE {
                return Err(std::io::Error::new(ErrorKind::InvalidData, "line too long"));
            }
            match self.stream.read(&mut self.chunk) {
                Ok(0) => return Err(std::io::Error::from(ErrorKind::UnexpectedEof)),
                Ok(read) => self.pending.extend_from_slice(&self.chunk[..read]),
                Err(error)
                    if matches!(
                        error.kind(),
                        ErrorKind::WouldBlock | ErrorKind::TimedOut | ErrorKind::Interrupted
                    ) =>
                {
                    return Ok(None)
                }
                Err(error) => return Err(error),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_service_or_selected_desktop_uid_is_authorized() {
        assert!(peer_is_authorized(0, 0, Some(1000)));
        assert!(peer_is_authorized(1000, 0, Some(1000)));
        assert!(!peer_is_authorized(1001, 0, Some(1000)));
        assert!(!peer_is_authorized(1000, 0, None));
    }
    use std::io::BufRead;

    fn temp_socket(name: &str) -> PathBuf {
        let mut path = std::env::temp_dir();
        path.push(format!("ds5bridge-test-{name}-{}", std::process::id()));
        path.push("control.sock");
        path
    }

    fn direct_request(supervisor: &Arc<Supervisor>, request: &str) -> serde_json::Value {
        let lifecycle = Arc::new(
            Lifecycle::open(temp_socket("direct").with_file_name("lifecycle.json"))
                .expect("lifecycle opens"),
        );
        let response =
            handle(request, supervisor, &lifecycle, &AtomicU32::new(0)).expect("request has an id");
        serde_json::from_slice(&response).expect("response is JSON")
    }

    #[test]
    fn runtime_control_methods_update_every_advertised_setting() {
        let supervisor = Arc::new(Supervisor::new(Arc::new(ds5_telemetry::Metrics::new())));
        let response = direct_request(
            &supervisor,
            r#"{"id":1,"method":"audio.set","params":{"output_route":"headset","haptics":false,"mic":true,"microphone_source":"builtin"}}"#,
        );
        assert_eq!(response["result"]["audio"]["output_route"], "headset");
        assert_eq!(response["result"]["audio"]["haptics"], false);
        assert_eq!(response["result"]["audio"]["mic"], true);
        assert_eq!(response["result"]["audio"]["microphone_source"], "builtin");

        let response = direct_request(
            &supervisor,
            r#"{"id":3,"method":"controller.tuning","params":{"speaker_hardware_gain":6,"rumble_intensity_adjustment":45,"haptics_intensity_adjustment":20,"trigger_intensity_adjustment":-40}}"#,
        );
        assert_eq!(response["result"]["audio"]["speaker_hardware_gain"], 6);
        assert_eq!(
            response["result"]["controller"]["rumble_intensity_adjustment"],
            45
        );
        assert_eq!(
            response["result"]["controller"]["haptics_intensity_adjustment"],
            20
        );
        assert_eq!(
            response["result"]["controller"]["trigger_intensity_adjustment"],
            -40
        );

        let response = direct_request(
            &supervisor,
            r#"{"id":4,"method":"controller.idle_disconnect","params":{"minutes":17}}"#,
        );
        assert_eq!(
            response["result"]["controller"]["idle_disconnect_minutes"],
            17
        );
    }

    #[test]
    fn invalid_runtime_control_values_leave_the_previous_state_intact() {
        let supervisor = Arc::new(Supervisor::new(Arc::new(ds5_telemetry::Metrics::new())));
        let response = direct_request(
            &supervisor,
            r#"{"id":1,"method":"audio.set","params":{"output_route":"telepathy"}}"#,
        );
        assert_eq!(response["error"]["code"], "bad_request");
        assert_eq!(
            supervisor.audio_state().output_route,
            ds5_bridge::AudioOutputRoute::Auto
        );

        let response = direct_request(
            &supervisor,
            r#"{"id":2,"method":"controller.idle_disconnect","params":{"minutes":61}}"#,
        );
        assert_eq!(response["error"]["code"], "bad_request");
        assert_eq!(supervisor.idle_disconnect_minutes(), 0);
    }

    #[test]
    fn scoped_reset_is_atomic_and_rejects_unknown_scopes() {
        let supervisor = Arc::new(Supervisor::new(Arc::new(ds5_telemetry::Metrics::new())));
        supervisor
            .set_hid_poll_mode(ds5_bridge::HidPollMode::Fixed250)
            .unwrap();
        supervisor.set_controller_tuning(5, 30, 20, -30);
        supervisor.set_idle_disconnect_minutes(9);

        let reset = direct_request(
            &supervisor,
            r#"{"id":10,"method":"settings.reset","params":{"scope":"input"}}"#,
        );
        assert_eq!(reset["result"]["input"]["poll_mode"], "realtime");
        assert_eq!(
            reset["result"]["controller"]["rumble_intensity_adjustment"],
            0
        );
        assert_eq!(
            reset["result"]["controller"]["haptics_intensity_adjustment"],
            0
        );
        assert_eq!(
            reset["result"]["controller"]["trigger_intensity_adjustment"],
            0
        );
        assert_eq!(reset["result"]["controller"]["idle_disconnect_minutes"], 0);
        assert_eq!(reset["result"]["audio"]["speaker_hardware_gain"], 5);

        let rejected = direct_request(
            &supervisor,
            r#"{"id":11,"method":"settings.reset","params":{"scope":"everything"}}"#,
        );
        assert_eq!(rejected["error"]["code"], "bad_request");
    }

    #[test]
    fn system_reset_persists_the_default_load_policy() {
        let directory = tempfile::tempdir().unwrap();
        let settings_path = directory.path().join("state/lifecycle.json");
        let lifecycle = Arc::new(Lifecycle::open_unconfigured_for_test(&settings_path).unwrap());
        lifecycle.set_load_policy(LoadPolicy::Manual).unwrap();
        let supervisor = Arc::new(Supervisor::new(Arc::new(ds5_telemetry::Metrics::new())));

        let response = handle(
            r#"{"id":12,"method":"settings.reset","params":{"scope":"system"}}"#,
            &supervisor,
            &lifecycle,
            &AtomicU32::new(0),
        )
        .expect("request has an id");
        let response: serde_json::Value = serde_json::from_slice(&response).unwrap();
        assert_eq!(response["result"]["system"]["load_policy"], "startup");

        let restored = Lifecycle::open_unconfigured_for_test(&settings_path).unwrap();
        assert_eq!(restored.load_policy(), LoadPolicy::Startup);
    }

    #[test]
    fn lifecycle_status_and_policy_share_the_versioned_control_protocol() {
        let directory = tempfile::tempdir().unwrap();
        let settings_path = directory.path().join("state/lifecycle.json");
        let lifecycle = Arc::new(Lifecycle::open_unconfigured_for_test(&settings_path).unwrap());
        let supervisor = Arc::new(Supervisor::new(Arc::new(ds5_telemetry::Metrics::new())));
        let subscription = AtomicU32::new(0);

        let request = |line: &str| {
            let response =
                handle(line, &supervisor, &lifecycle, &subscription).expect("request has an id");
            serde_json::from_slice::<serde_json::Value>(&response).unwrap()
        };
        let status = request(r#"{"id":1,"method":"status"}"#);
        assert_eq!(status["version"], crate::PROTOCOL_VERSION);
        assert_eq!(status["result"]["system"]["load_policy"], "startup");
        assert_eq!(status["result"]["system"]["developer_mode"], false);
        assert_eq!(
            status["result"]["system"]["minimum_implementation_stage"],
            8
        );
        assert!(status["result"]["system"]["candidates"]["selected"]["state"].is_string());
        assert_eq!(
            status["result"]["system"]["release"]["state"],
            "unconfigured"
        );
        assert_eq!(status["result"]["system"]["job"]["state"], "idle");
        assert!(status["result"]["system"]["revision"].as_u64().is_some());
        assert!(status["result"]["system"]["module_phase"].is_string());
        assert_eq!(
            status["result"]["system"]["actions"]["install_prebuilt"]["available"],
            false
        );

        let reprobed = request(r#"{"id":4,"method":"system.refresh_platform"}"#);
        assert_eq!(
            reprobed["result"]["system"]["release"]["state"],
            "unconfigured"
        );
        let refreshed = request(r#"{"id":5,"method":"system.refresh"}"#);
        assert_eq!(refreshed["error"]["code"], "release_key_not_configured");
        let install = request(r#"{"id":6,"method":"system.install"}"#);
        assert_eq!(install["error"]["code"], "release_key_not_configured");
        let build = request(r#"{"id":7,"method":"system.build_local"}"#);
        assert_eq!(build["error"]["code"], "release_key_not_configured");
        let update = request(r#"{"id":8,"method":"system.update","params":{"source":"local"}}"#);
        assert_eq!(update["error"]["code"], "release_key_not_configured");
        let invalid_update =
            request(r#"{"id":9,"method":"system.update","params":{"source":"mirror"}}"#);
        assert_eq!(invalid_update["error"]["code"], "bad_request");

        let invalid =
            request(r#"{"id":2,"method":"system.load_policy","params":{"policy":"sometimes"}}"#);
        assert_eq!(invalid["error"]["code"], "bad_request");
        assert_eq!(lifecycle.load_policy(), LoadPolicy::Startup);

        let changed =
            request(r#"{"id":3,"method":"system.load_policy","params":{"policy":"controller"}}"#);
        assert_eq!(changed["result"]["system"]["load_policy"], "controller");

        let invalid_developer =
            request(r#"{"id":8,"method":"system.developer_mode","params":{"enabled":"yes"}}"#);
        assert_eq!(invalid_developer["error"]["code"], "bad_request");
        let developer =
            request(r#"{"id":9,"method":"system.developer_mode","params":{"enabled":true}}"#);
        assert_eq!(developer["result"]["system"]["developer_mode"], true);
        assert_eq!(
            developer["result"]["system"]["minimum_implementation_stage"],
            7
        );
        assert_eq!(
            Lifecycle::open_unconfigured_for_test(&settings_path)
                .unwrap()
                .load_policy(),
            LoadPolicy::Controller
        );
        assert!(Lifecycle::open_unconfigured_for_test(settings_path)
            .unwrap()
            .developer_mode());
    }

    struct Harness {
        stop: Arc<AtomicBool>,
        server: Arc<ControlServer>,
        supervisor: Arc<Supervisor>,
        thread: Option<std::thread::JoinHandle<()>>,
        path: PathBuf,
    }

    impl Harness {
        fn start(name: &str) -> Self {
            let path = temp_socket(name);
            let server = Arc::new(ControlServer::bind(&path, None).expect("bind failed"));
            let supervisor = Arc::new(Supervisor::new(Arc::new(ds5_telemetry::Metrics::new())));
            let lifecycle = Arc::new(
                Lifecycle::open(path.with_file_name("lifecycle.json")).expect("lifecycle opens"),
            );
            let stop = Arc::new(AtomicBool::new(false));

            let thread = {
                let server = Arc::clone(&server);
                let supervisor = Arc::clone(&supervisor);
                let lifecycle = Arc::clone(&lifecycle);
                let stop = Arc::clone(&stop);
                std::thread::spawn(move || server.serve(supervisor, lifecycle, stop))
            };
            Harness {
                stop,
                server,
                supervisor,
                thread: Some(thread),
                path,
            }
        }

        /// Feed the metrics as a real controller would, in real time, so the
        /// rates a client computes have something honest to be computed from.
        fn feed(&self, hz: u64, seconds: f64) -> std::thread::JoinHandle<()> {
            let metrics = Arc::clone(self.supervisor.metrics());
            let stop = Arc::clone(&self.stop);
            std::thread::spawn(move || {
                let started = Instant::now();
                let step = Duration::from_micros(1_000_000 / hz);
                while started.elapsed().as_secs_f64() < seconds && !stop.load(Ordering::Relaxed) {
                    metrics.record_report(started.elapsed().as_nanos() as u64, 12_000);
                    std::thread::sleep(step);
                }
            })
        }

        fn connect(&self) -> UnixStream {
            for _ in 0..50 {
                if let Ok(stream) = UnixStream::connect(&self.path) {
                    return stream;
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            panic!("could not connect to {}", self.path.display());
        }
    }

    impl Drop for Harness {
        fn drop(&mut self) {
            self.stop.store(true, Ordering::Relaxed);
            if let Some(thread) = self.thread.take() {
                let _ = thread.join();
            }
            let _ = std::fs::remove_dir_all(self.server.path().parent().unwrap());
        }
    }

    /// Drain everything queued and return the most recent telemetry event.
    fn latest_telemetry(
        stream: &UnixStream,
        reader: &mut std::io::BufReader<UnixStream>,
    ) -> serde_json::Value {
        // Bounded by a deadline rather than a line count: a 50 Hz subscriber
        // never stops sending, so a count-bounded loop would keep reading until
        // long after the window under test had passed.
        stream
            .set_read_timeout(Some(Duration::from_millis(150)))
            .unwrap();
        let deadline = Instant::now() + Duration::from_millis(600);
        let mut latest = None;
        while Instant::now() < deadline {
            let mut line = String::new();
            if reader.read_line(&mut line).unwrap_or(0) == 0 {
                break;
            }
            if let Ok(value) = serde_json::from_str::<serde_json::Value>(&line) {
                if value["event"] == "telemetry" {
                    latest = Some(value);
                }
            }
        }
        latest.expect("no telemetry arrived at all")
    }

    /// Read lines until one satisfies `wanted`, or give up.
    fn read_until(
        reader: &mut std::io::BufReader<UnixStream>,
        wanted: impl Fn(&serde_json::Value) -> bool,
    ) -> serde_json::Value {
        for _ in 0..200 {
            let mut line = String::new();
            if reader.read_line(&mut line).unwrap_or(0) == 0 {
                break;
            }
            if let Ok(value) = serde_json::from_str::<serde_json::Value>(&line) {
                if wanted(&value) {
                    return value;
                }
            }
        }
        panic!("the message never arrived");
    }

    #[test]
    fn status_answers_without_touching_the_bridge() {
        let harness = Harness::start("status");
        let stream = harness.connect();
        let mut reader = std::io::BufReader::new(stream.try_clone().unwrap());
        (&stream)
            .write_all(b"{\"id\":1,\"method\":\"status\"}\n")
            .unwrap();

        let response = read_until(&mut reader, |value| value["id"] == 1);
        assert_eq!(response["version"], crate::message::PROTOCOL_VERSION);
        // Whatever this machine looks like, an unstarted supervisor is not
        // bridging.
        assert_ne!(response["result"]["state"], "bridged");
        assert_eq!(response["result"]["input"]["poll_mode"], "realtime");
        assert_eq!(
            response["result"]["input"]["poll_mode_choices"],
            serde_json::json!(["250", "500", "realtime"])
        );
    }

    #[test]
    fn input_poll_accepts_only_named_tiers_and_preserves_state_on_error() {
        let harness = Harness::start("input-poll");
        let stream = harness.connect();
        let mut reader = std::io::BufReader::new(stream.try_clone().unwrap());

        (&stream)
            .write_all(b"{\"id\":21,\"method\":\"input.poll\",\"params\":{\"mode\":\"500\"}}\n")
            .unwrap();
        let response = read_until(&mut reader, |value| value["id"] == 21);
        assert_eq!(response["result"]["input"]["poll_mode"], "500");
        assert_eq!(
            harness.supervisor.hid_poll_mode(),
            ds5_bridge::HidPollMode::Fixed500
        );

        (&stream)
            .write_all(b"{\"id\":22,\"method\":\"input.poll\",\"params\":{\"mode\":\"1000\"}}\n")
            .unwrap();
        let response = read_until(&mut reader, |value| value["id"] == 22);
        assert_eq!(response["error"]["code"], "bad_request");
        assert_eq!(
            harness.supervisor.hid_poll_mode(),
            ds5_bridge::HidPollMode::Fixed500
        );

        (&stream)
            .write_all(b"{\"id\":23,\"method\":\"input.poll\",\"params\":{\"mode\":500}}\n")
            .unwrap();
        let response = read_until(&mut reader, |value| value["id"] == 23);
        assert_eq!(response["error"]["code"], "bad_request");
        assert_eq!(
            harness.supervisor.hid_poll_mode(),
            ds5_bridge::HidPollMode::Fixed500
        );
    }

    #[test]
    fn an_unknown_method_is_refused_by_name() {
        let harness = Harness::start("unknown");
        let stream = harness.connect();
        let mut reader = std::io::BufReader::new(stream.try_clone().unwrap());
        (&stream)
            .write_all(b"{\"id\":9,\"method\":\"launch.missiles\"}\n")
            .unwrap();

        let response = read_until(&mut reader, |value| value["id"] == 9);
        assert_eq!(response["error"]["code"], "unknown_method");
        assert!(response["error"]["message"]
            .as_str()
            .unwrap()
            .contains("launch.missiles"));
    }

    #[test]
    fn cleanup_failures_are_reported_as_blocked() {
        let direct = ds5_bridge::Error::Cleanup("gadget survived teardown".into());
        assert_eq!(code_for(&direct), "blocked");

        let nested = ds5_bridge::Error::Native(ds5_bridge::native::session::Error::Cleanup(
            "claim rollback failed".into(),
        ));
        assert_eq!(code_for(&nested), "blocked");
    }

    #[test]
    fn audio_trim_is_independent_clamped_and_resettable() {
        let harness = Harness::start("audio-trim");
        let stream = harness.connect();
        let mut reader = std::io::BufReader::new(stream.try_clone().unwrap());
        (&stream)
            .write_all(
                b"{\"id\":31,\"method\":\"audio.trim\",\"params\":{\"speaker_left_mb\":300,\"haptics_right_mb\":9999}}\n",
            )
            .unwrap();
        let response = read_until(&mut reader, |value| value["id"] == 31);
        assert!(response["result"].is_object());
        let trim = harness.supervisor.audio_trim();
        assert_eq!(trim.speaker_left_mb, 300);
        assert_eq!(trim.haptics_right_mb, ds5_bridge::MAX_TRIM_MILLIBELS);
        assert_eq!(
            trim.speaker_right_mb, 0,
            "unmentioned channels stay at unity"
        );

        (&stream)
            .write_all(b"{\"id\":32,\"method\":\"audio.trim\",\"params\":{\"reset\":true}}\n")
            .unwrap();
        let response = read_until(&mut reader, |value| value["id"] == 32);
        assert!(response["result"].is_object());
        assert_eq!(
            harness.supervisor.audio_trim(),
            ds5_bridge::AudioTrim::UNITY
        );
    }

    #[test]
    fn audio_trim_rejects_non_integer_values_without_changing_state() {
        let harness = Harness::start("audio-trim-invalid");
        let stream = harness.connect();
        let mut reader = std::io::BufReader::new(stream.try_clone().unwrap());
        (&stream)
            .write_all(
                b"{\"id\":33,\"method\":\"audio.trim\",\"params\":{\"microphone_mb\":1.5}}\n",
            )
            .unwrap();
        let response = read_until(&mut reader, |value| value["id"] == 33);
        assert_eq!(response["error"]["code"], "bad_request");
        assert_eq!(
            harness.supervisor.audio_trim(),
            ds5_bridge::AudioTrim::UNITY
        );
    }

    #[test]
    fn a_malformed_line_does_not_drop_the_connection() {
        let harness = Harness::start("malformed");
        let stream = harness.connect();
        let mut reader = std::io::BufReader::new(stream.try_clone().unwrap());

        (&stream).write_all(b"this is not json\n").unwrap();
        let error = read_until(&mut reader, |value| value["error"].is_object());
        assert_eq!(error["error"]["code"], "bad_request");

        // The same connection must still work afterwards.
        (&stream)
            .write_all(b"{\"id\":2,\"method\":\"status\"}\n")
            .unwrap();
        let response = read_until(&mut reader, |value| value["id"] == 2);
        assert!(response["result"].is_object());
    }

    #[test]
    fn a_request_split_across_writes_is_reassembled() {
        // The timeout in the reader fires between these two halves, which is
        // precisely the case that a naive `read_line` corrupts.
        let harness = Harness::start("split");
        let stream = harness.connect();
        let mut reader = std::io::BufReader::new(stream.try_clone().unwrap());

        (&stream).write_all(b"{\"id\":3,\"met").unwrap();
        std::thread::sleep(SLICE * 3);
        (&stream).write_all(b"hod\":\"status\"}\n").unwrap();

        let response = read_until(&mut reader, |value| value["id"] == 3);
        assert!(response["result"].is_object(), "got {response}");
    }

    #[test]
    fn two_requests_in_one_write_are_both_answered() {
        let harness = Harness::start("pipelined");
        let stream = harness.connect();
        let mut reader = std::io::BufReader::new(stream.try_clone().unwrap());
        (&stream)
            .write_all(b"{\"id\":1,\"method\":\"status\"}\n{\"id\":2,\"method\":\"status\"}\n")
            .unwrap();

        assert!(read_until(&mut reader, |v| v["id"] == 1)["result"].is_object());
        assert!(read_until(&mut reader, |v| v["id"] == 2)["result"].is_object());
    }

    #[test]
    fn a_subscription_faster_than_the_cap_is_refused_out_loud() {
        let harness = Harness::start("cap");
        let stream = harness.connect();
        let mut reader = std::io::BufReader::new(stream.try_clone().unwrap());
        (&stream)
            .write_all(b"{\"id\":4,\"method\":\"subscribe\",\"params\":{\"hz\":1000}}\n")
            .unwrap();

        let response = read_until(&mut reader, |value| value["id"] == 4);
        assert_eq!(response["result"]["hz"], MAX_SUBSCRIBE_HZ);
        assert_eq!(
            response["result"]["capped"], true,
            "a front end must be told it did not get what it asked for"
        );
    }

    #[test]
    fn subscribing_delivers_events_that_carry_no_id() {
        let harness = Harness::start("subscribe");
        let stream = harness.connect();
        let mut reader = std::io::BufReader::new(stream.try_clone().unwrap());
        (&stream)
            .write_all(b"{\"id\":5,\"method\":\"subscribe\",\"params\":{\"hz\":20}}\n")
            .unwrap();

        let event = read_until(&mut reader, |value| value["event"] == "telemetry");
        assert!(event.get("id").is_none(), "events must not carry an id");
        assert!(event["data"]["rate_hz"].is_number());
        assert!(event["data"]["interval_edges_ns"].is_array());
    }

    #[test]
    fn status_arrives_unprompted_so_a_ui_never_has_to_poll() {
        let harness = Harness::start("status-event");
        let stream = harness.connect();
        let mut reader = std::io::BufReader::new(stream.try_clone().unwrap());
        // No request at all: the first status is pushed.
        let event = read_until(&mut reader, |value| value["event"] == "status");
        assert!(event["data"]["state"].is_string());
    }

    #[test]
    fn a_blocked_lifecycle_request_still_streams_each_job_stage() {
        let harness = Harness::start("lifecycle-progress");
        let stream = harness.connect();
        stream
            .set_read_timeout(Some(Duration::from_secs(4)))
            .unwrap();
        let mut reader = std::io::BufReader::new(stream.try_clone().unwrap());
        (&stream)
            .write_all(b"{\"id\":41,\"method\":\"test.lifecycle_progress\"}\n")
            .unwrap();

        let preparing = read_until(&mut reader, |value| {
            value["event"] == "status"
                && value["data"]["system"]["job"]["state"] == "running"
                && value["data"]["system"]["job"]["stage"] == "creating_build_workspace"
        });
        assert_eq!(preparing["data"]["system"]["job"]["completed_steps"], 0);

        let compiling = read_until(&mut reader, |value| {
            value["event"] == "status"
                && value["data"]["system"]["job"]["state"] == "running"
                && value["data"]["system"]["job"]["stage"] == "compiling_first"
        });
        assert_eq!(compiling["data"]["system"]["job"]["completed_steps"], 1);

        let response = read_until(&mut reader, |value| value["id"] == 41);
        assert_eq!(response["result"]["system"]["job"]["state"], "succeeded");
        assert_eq!(response["result"]["system"]["job"]["completed_steps"], 2);
    }

    #[test]
    fn two_clients_subscribe_at_different_rates_and_neither_starves() {
        // The property the module doc claims: several front ends may be open,
        // each with its own rate, and they do not interfere.
        let harness = Harness::start("two-clients");
        let fast = harness.connect();
        let slow = harness.connect();
        let mut fast_reader = std::io::BufReader::new(fast.try_clone().unwrap());
        let mut slow_reader = std::io::BufReader::new(slow.try_clone().unwrap());

        (&fast)
            .write_all(b"{\"id\":1,\"method\":\"subscribe\",\"params\":{\"hz\":50}}\n")
            .unwrap();
        (&slow)
            .write_all(b"{\"id\":1,\"method\":\"subscribe\",\"params\":{\"hz\":2}}\n")
            .unwrap();

        let started = Instant::now();
        let (mut fast_events, mut slow_events) = (0, 0);
        fast.set_read_timeout(Some(Duration::from_millis(50)))
            .unwrap();
        slow.set_read_timeout(Some(Duration::from_millis(50)))
            .unwrap();
        while started.elapsed() < Duration::from_millis(1200) {
            for (reader, count) in [
                (&mut fast_reader, &mut fast_events),
                (&mut slow_reader, &mut slow_events),
            ] {
                let mut line = String::new();
                if reader.read_line(&mut line).unwrap_or(0) > 0 {
                    if let Ok(value) = serde_json::from_str::<serde_json::Value>(&line) {
                        if value["event"] == "telemetry" {
                            *count += 1;
                        }
                    }
                }
            }
        }

        assert!(
            fast_events > slow_events,
            "fast {fast_events}, slow {slow_events}"
        );
        assert!(slow_events > 0, "the slow client was starved");
    }

    #[test]
    fn a_fast_subscriber_gets_the_same_window_as_a_slow_one() {
        // The bug this exists to prevent: telemetry was differenced against the
        // previous event, so a 30 Hz client averaged over 33 ms, its rate swung
        // wildly and its link quality could never be decided. Subscribing more
        // often must make the picture smoother, never worse.
        let harness = Harness::start("window");
        let feeder = harness.feed(500, 4.0);

        let fast = harness.connect();
        let slow = harness.connect();
        let mut fast_reader = std::io::BufReader::new(fast.try_clone().unwrap());
        let mut slow_reader = std::io::BufReader::new(slow.try_clone().unwrap());
        (&fast)
            .write_all(b"{\"id\":1,\"method\":\"subscribe\",\"params\":{\"hz\":50}}\n")
            .unwrap();
        (&slow)
            .write_all(b"{\"id\":1,\"method\":\"subscribe\",\"params\":{\"hz\":2}}\n")
            .unwrap();

        // Let the sliding window fill before believing anything it says.
        std::thread::sleep(TELEMETRY_WINDOW + Duration::from_millis(400));

        // The latest event, not the first one buffered: a 50 Hz subscriber has
        // dozens queued from before the feeder had produced anything.
        let fast_event = latest_telemetry(&fast, &mut fast_reader);
        let slow_event = latest_telemetry(&slow, &mut slow_reader);

        let fast_rate = fast_event["data"]["rate_hz"].as_f64().unwrap();
        let slow_rate = slow_event["data"]["rate_hz"].as_f64().unwrap();
        // Timers are not exact and a sleeping feeder undershoots, so this is a
        // sanity band, not a precision claim.
        assert!(
            (200.0..800.0).contains(&fast_rate),
            "fast client saw {fast_rate} Hz"
        );
        assert!(
            (fast_rate - slow_rate).abs() < 200.0,
            "rates must not depend on the subscription rate: {fast_rate} vs {slow_rate}"
        );
        assert_ne!(
            fast_event["data"]["link"], "unknown",
            "a fast subscriber must still get a verdict on the link"
        );

        harness.stop.store(true, Ordering::Relaxed);
        let _ = feeder.join();
    }

    #[test]
    fn a_client_that_disappears_does_not_take_the_server_with_it() {
        let harness = Harness::start("hangup");
        {
            let stream = harness.connect();
            (&stream)
                .write_all(b"{\"id\":1,\"method\":\"subscribe\",\"params\":{\"hz\":60}}\n")
                .unwrap();
            std::thread::sleep(Duration::from_millis(100));
            // Dropped mid-subscription, which is what closing a UI looks like.
        }
        std::thread::sleep(Duration::from_millis(200));

        let stream = harness.connect();
        let mut reader = std::io::BufReader::new(stream.try_clone().unwrap());
        (&stream)
            .write_all(b"{\"id\":2,\"method\":\"status\"}\n")
            .unwrap();
        assert!(read_until(&mut reader, |v| v["id"] == 2)["result"].is_object());
    }

    #[test]
    fn a_notification_runs_but_is_not_answered() {
        let harness = Harness::start("notification");
        let stream = harness.connect();
        let mut reader = std::io::BufReader::new(stream.try_clone().unwrap());

        // No id, so no response, but the subscription must still take effect.
        (&stream)
            .write_all(b"{\"method\":\"subscribe\",\"params\":{\"hz\":30}}\n")
            .unwrap();
        let event = read_until(&mut reader, |value| value["event"] == "telemetry");
        assert!(event["data"].is_object());
    }

    #[test]
    fn stopping_a_bridge_that_never_started_is_reported_honestly() {
        let harness = Harness::start("stop-idle");
        let stream = harness.connect();
        let mut reader = std::io::BufReader::new(stream.try_clone().unwrap());
        (&stream)
            .write_all(b"{\"id\":6,\"method\":\"bridge.stop\"}\n")
            .unwrap();

        let response = read_until(&mut reader, |value| value["id"] == 6);
        assert_eq!(response["result"]["was_running"], false);
    }

    #[test]
    fn the_socket_disappears_with_the_server() {
        let path = temp_socket("cleanup");
        {
            let server = ControlServer::bind(&path, None).expect("bind failed");
            assert!(server.path().exists());
        }
        assert!(
            !path.exists(),
            "a stale socket would make a stopped daemon look like a running one"
        );
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn binding_over_a_socket_left_by_a_killed_daemon_succeeds() {
        let path = temp_socket("stale");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let stale = UnixListener::bind(&path).unwrap();
        drop(stale);
        let server = ControlServer::bind(&path, None).expect("a stale file must not block startup");
        assert!(server.path().exists());
        drop(server);
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn a_live_daemon_socket_is_never_unlinked_by_a_second_bind() {
        let path = temp_socket("live");
        let first = ControlServer::bind(&path, None).unwrap();
        assert!(ControlServer::bind(&path, None).is_err());
        assert!(path.exists());
        drop(first);
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn a_regular_file_at_the_socket_path_is_never_deleted() {
        let path = temp_socket("regular-file");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, b"keep me").unwrap();
        assert!(matches!(
            ControlServer::bind(&path, None),
            Err(Error::UnsafePath(found)) if found == path
        ));
        assert_eq!(std::fs::read(&path).unwrap(), b"keep me");
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn a_failed_publish_removes_its_private_socket() {
        let path = temp_socket("failed-publish");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let pending = pending_socket_path(&path).unwrap();
        let listener = UnixListener::bind(&pending).unwrap();
        let guard = PendingSocket::new(pending.clone());
        std::fs::write(&path, b"appeared before publication").unwrap();

        assert!(renameat_with(CWD, &pending, CWD, &path, RenameFlags::NOREPLACE).is_err());
        drop(listener);
        drop(guard);
        assert!(!pending.exists(), "the private socket leaked after failure");
        assert_eq!(
            std::fs::read(&path).unwrap(),
            b"appeared before publication"
        );
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn a_publicly_writable_socket_directory_is_rejected() {
        let path = temp_socket("public-parent");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::set_permissions(
            path.parent().unwrap(),
            std::fs::Permissions::from_mode(0o777),
        )
        .unwrap();
        assert!(matches!(
            ControlServer::bind(&path, None),
            Err(Error::UnsafePath(found)) if found == path.parent().unwrap()
        ));
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn dropping_an_old_server_does_not_remove_a_replacement_path() {
        let path = temp_socket("replacement");
        let server = ControlServer::bind(&path, None).unwrap();
        std::fs::remove_file(&path).unwrap();
        std::fs::write(&path, b"replacement").unwrap();
        drop(server);
        assert_eq!(std::fs::read(&path).unwrap(), b"replacement");
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }
}
