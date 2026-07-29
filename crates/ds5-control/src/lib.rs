//! The one API both front ends speak.
//!
//! The Decky plugin and the desktop application need identical functionality.
//! If each had its own way into the daemon they would drift, and every feature
//! would be built twice. So there is one socket protocol: the desktop app
//! connects to it directly, and Decky's Python backend forwards bytes without
//! interpreting any of them. That forwarding is the whole Decky backend, which
//! means there is nothing in it that can disagree with the desktop side.

#![forbid(unsafe_code)]

pub mod lifecycle;
pub mod message;
pub mod server;
pub mod settings;

pub use message::{
    ApiError, Event, InputStatus, Request, Response, Status, Telemetry, DEFAULT_SUBSCRIBE_HZ,
    MAX_SUBSCRIBE_HZ, PROTOCOL_VERSION,
};
pub use server::{desktop_user, ControlServer, Error, SOCKET_DIR, SOCKET_PATH};
