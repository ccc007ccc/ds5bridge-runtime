//! The desktop shell's native half.
//!
//! Its whole job is to be a pipe: open the control socket, push each line it
//! receives to the webview, and write each line the webview sends. It parses
//! nothing. That is deliberate — the moment this file understands a message,
//! there are two implementations of the protocol and they start to drift.
//!
//! The Decky plugin's Python backend does exactly the same thing for the same
//! reason, which is why the two front ends cannot disagree.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;

use serde::Serialize;
use tauri::{AppHandle, Emitter, Manager, State};

/// Must match `ds5_control::SOCKET_PATH`.
const SOCKET_PATH: &str = "/run/ds5bridge/control.sock";

/// Where to look instead, if the daemon is not at the usual place.
///
/// The daemon has taken a `--socket` argument since it was written; this is the
/// other half of that, and without it a developer can only ever talk to a
/// system daemon. It matters in a container too: a distrobox has its own `/run`
/// and sees the host's at `/run/host/run`, so the default path does not exist
/// there even when the daemon is running perfectly well.
const SOCKET_ENV: &str = "DS5BRIDGE_SOCKET";

fn socket() -> String {
    std::env::var(SOCKET_ENV).unwrap_or_else(|_| SOCKET_PATH.to_owned())
}

/// The write half, or nothing if the daemon is not running.
///
/// The generation counter exists because the reader thread outlives the
/// connection it was spawned for: a reconnect replaces the stream, and without
/// the counter the abandoned reader's exit would emit `control-closed` into a
/// webview that is happily using the NEW connection — which the client then
/// tears down, reconnects, and the cycle repeats.
struct ActiveConnection {
    id: String,
    stream: UnixStream,
}

#[derive(Default)]
struct Connection {
    active: Mutex<Option<ActiveConnection>>,
    generation: AtomicU64,
}

#[derive(Clone, Serialize)]
struct ControlLine {
    connection_id: String,
    line: String,
}

#[derive(Clone, Serialize)]
struct ControlClosed {
    connection_id: String,
    reason: String,
}

/// Open the socket and start forwarding lines to the webview.
///
/// Reconnection is the front end's job, not this file's: the TypeScript client
/// already has the backoff schedule and the states to describe a daemon that is
/// not there, and duplicating that here would give the two halves two opinions
/// about whether they are connected.
#[tauri::command]
fn control_connect(
    app: AppHandle,
    connection: State<'_, Connection>,
    connection_id: String,
) -> Result<(), String> {
    // Claim an ordering ticket before the potentially slow connect. A request
    // that began earlier is not allowed to finish later and replace a newer
    // webview connection.
    let generation = connection.generation.fetch_add(1, Ordering::SeqCst) + 1;
    let path = socket();
    let stream = UnixStream::connect(&path)
        .map_err(|error| format!("cannot reach the bridge daemon at {path}: {error}"))?;
    let reader = stream.try_clone().map_err(|error| error.to_string())?;

    {
        let mut held = connection
            .active
            .lock()
            .map_err(|_| "connection lock poisoned")?;
        if connection.generation.load(Ordering::SeqCst) != generation {
            let _ = stream.shutdown(std::net::Shutdown::Both);
            return Err("stale connection attempt".into());
        }
        // Shut the previous stream so its reader unblocks and exits, instead of
        // sitting on a socket nobody will read again.
        if let Some(previous) = held.take() {
            let _ = previous.stream.shutdown(std::net::Shutdown::Both);
        }
        *held = Some(ActiveConnection {
            id: connection_id.clone(),
            stream,
        });
    }

    std::thread::spawn(move || {
        let mut lines = BufReader::new(reader).lines();
        let closed_reason = loop {
            match lines.next() {
                Some(Ok(line)) => {
                    let current = app.try_state::<Connection>().is_some_and(|state| {
                        state.generation.load(Ordering::SeqCst) == generation
                            && state.active.lock().is_ok_and(|held| {
                                held.as_ref()
                                    .is_some_and(|active| active.id == connection_id)
                            })
                    });
                    if !current {
                        return;
                    }
                    if app
                        .emit(
                            "control-line",
                            ControlLine {
                                connection_id: connection_id.clone(),
                                line,
                            },
                        )
                        .is_err()
                    {
                        // The window has gone; nothing left to forward to.
                        return;
                    }
                }
                Some(Err(error)) => break error.to_string(),
                // A clean end of stream is the daemon exiting.
                None => break "the daemon closed the connection".into(),
            }
        };
        // Only the reader of the CURRENT connection may report a close or
        // clear the slot; a replaced reader's death is old news.
        if let Some(state) = app.try_state::<Connection>() {
            if state.generation.load(Ordering::SeqCst) != generation {
                return;
            }
            if let Ok(mut held) = state.active.lock() {
                if held
                    .as_ref()
                    .is_none_or(|active| active.id != connection_id)
                {
                    return;
                }
                *held = None;
            }
        }
        let _ = app.emit(
            "control-closed",
            ControlClosed {
                connection_id,
                reason: closed_reason,
            },
        );
    });

    Ok(())
}

#[tauri::command]
fn control_send(
    connection_id: String,
    line: String,
    connection: State<'_, Connection>,
) -> Result<(), String> {
    let mut held = connection
        .active
        .lock()
        .map_err(|_| "connection lock poisoned")?;
    let active = held.as_mut().ok_or("not connected")?;
    if active.id != connection_id {
        return Err("stale connection".into());
    }
    active
        .stream
        .write_all(line.as_bytes())
        .map_err(|error| error.to_string())
}

#[tauri::command]
fn control_close(connection_id: String, connection: State<'_, Connection>) -> Result<(), String> {
    let mut held = connection
        .active
        .lock()
        .map_err(|_| "connection lock poisoned")?;
    if held
        .as_ref()
        .is_none_or(|active| active.id != connection_id)
    {
        return Ok(());
    }
    // Bumping the generation first makes the dying reader stay silent: this
    // close was asked for, so it must not be reported as a failure.
    connection.generation.fetch_add(1, Ordering::SeqCst);
    if let Some(active) = held.take() {
        let _ = active.stream.shutdown(std::net::Shutdown::Both);
    }
    Ok(())
}

/// Where the daemon lives, so the UI can tell the user what to start.
#[tauri::command]
fn socket_path() -> String {
    socket()
}

fn main() {
    tauri::Builder::default()
        .manage(Connection::default())
        .invoke_handler(tauri::generate_handler![
            control_connect,
            control_send,
            control_close,
            socket_path
        ])
        .run(tauri::generate_context!())
        .expect("could not start the desktop shell");
}
