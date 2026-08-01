//! Pure wire types and observability primitives shared across the runtime.
//!
//! Everything here is portable and free of device or lifecycle coupling: the
//! DualSense report translation and USB descriptor model (`protocol`, `usb`),
//! the lock-free hot-path metrics (`telemetry`), and the opt-in async file
//! logger (`diagnostic`). Nothing in this crate performs privileged or
//! blocking I/O on the report path, and nothing depends on anything above it,
//! which is what lets the whole protocol be tested against recorded captures
//! with no controller, kernel module or root present.

#![forbid(unsafe_code)]

pub mod diagnostic;
pub mod protocol;
pub mod telemetry;
pub mod usb;
