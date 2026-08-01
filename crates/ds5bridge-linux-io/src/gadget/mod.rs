//! Native HID transport over FunctionFS.
//!
//! Userspace owns the measured HID 1.11 descriptors, ep0 feature-report
//! service and both interrupt endpoints. ConfigFS creation, FunctionFS
//! mounting and UDC binding remain in `ds5bridge-runtime`; there is no `/dev/hidgN`
//! or `usb_f_hid` production backend.

pub mod functionfs;
