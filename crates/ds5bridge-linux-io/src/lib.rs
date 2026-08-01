//! The Linux device surface the runtime drives.
//!
//! Everything that touches a kernel device node or the udev/uaccess ACL layer
//! lives here: the `hidraw` read/write/feature ioctls (`hidraw`), the single
//! sequencing writer to the controller (`transport`), reversible controller
//! claiming through `/run` udev rules (`access`), and the FunctionFS HID
//! transport for the gadget side (`gadget`).
//!
//! Depends only on `ds5bridge-protocol` below it. This crate is not
//! `forbid(unsafe_code)`: the ioctl and FunctionFS paths are the legitimate
//! home for the `unsafe` the rest of the tree is kept free of.

pub mod access;
pub mod gadget;
pub mod hidraw;
pub mod transport;
