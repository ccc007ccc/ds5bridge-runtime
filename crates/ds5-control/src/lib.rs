//! The versioned control API a downstream product speaks to the runtime.
//!
//! One socket protocol, defined once here. A downstream product (its UI, its
//! supervisor) connects to it directly or forwards bytes without interpreting
//! them; either way there is a single definition of every message, so nothing
//! built on top of it can drift from what the daemon actually sends.

#![forbid(unsafe_code)]

pub mod message;
pub mod server;
pub mod settings;

pub use message::{
    ApiError, Event, InputStatus, Request, Response, Status, Telemetry, DEFAULT_SUBSCRIBE_HZ,
    MAX_SUBSCRIBE_HZ, PROTOCOL_VERSION,
};
pub use server::{desktop_user, ControlServer, Error, SOCKET_DIR, SOCKET_PATH};
