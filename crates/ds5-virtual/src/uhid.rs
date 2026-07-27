//! The uhid wire format, written out byte by byte.
//!
//! uhid takes a packed C struct on a file descriptor. Mirroring that struct in
//! Rust would mean `repr(packed)`, unaligned field access and a transmute, all
//! to describe a layout that is only a handful of fixed offsets. Serialising
//! the bytes explicitly avoids every one of those hazards, needs no `unsafe`,
//! and states the format plainly enough to check against the kernel header.
//!
//! Reference: `include/uapi/linux/uhid.h`.

/// Event types, in the order the kernel defines them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u32)]
pub enum EventType {
    Destroy = 1,
    Start = 2,
    Stop = 3,
    Open = 4,
    Close = 5,
    Output = 6,
    GetReport = 9,
    GetReportReply = 10,
    Create2 = 11,
    Input2 = 12,
    SetReport = 13,
    SetReportReply = 14,
}

impl EventType {
    fn from_u32(value: u32) -> Option<Self> {
        Some(match value {
            1 => Self::Destroy,
            2 => Self::Start,
            3 => Self::Stop,
            4 => Self::Open,
            5 => Self::Close,
            6 => Self::Output,
            9 => Self::GetReport,
            10 => Self::GetReportReply,
            11 => Self::Create2,
            12 => Self::Input2,
            13 => Self::SetReport,
            14 => Self::SetReportReply,
            _ => return None,
        })
    }
}

/// `UHID_DATA_MAX` and `HID_MAX_DESCRIPTOR_SIZE` are both 4096.
pub const DATA_MAX: usize = 4096;

/// `struct uhid_event` is the 4-byte type followed by the largest member of the
/// union. `uhid_create2_req` is the largest, so every event written to the
/// kernel is this long; short writes are rejected.
const NAME_LEN: usize = 128;
const PHYS_LEN: usize = 64;
const UNIQ_LEN: usize = 64;
const CREATE2_FIXED: usize = NAME_LEN + PHYS_LEN + UNIQ_LEN + 2 + 2 + 4 + 4 + 4 + 4;
pub const EVENT_LEN: usize = 4 + CREATE2_FIXED + DATA_MAX;

/// Bus types from `include/uapi/linux/input.h`.
pub const BUS_USB: u16 = 0x03;
pub const BUS_BLUETOOTH: u16 = 0x05;

/// What the device should look like to the kernel and to userspace.
#[derive(Debug, Clone)]
pub struct DeviceInfo {
    pub name: String,
    pub phys: String,
    pub uniq: String,
    pub bus: u16,
    pub vendor: u32,
    pub product: u32,
    pub version: u32,
    pub country: u32,
}

fn put_str(out: &mut [u8], value: &str) {
    // The kernel expects a NUL-terminated string in a fixed field, so the copy
    // is truncated one byte short and the rest is left zeroed.
    let bytes = value.as_bytes();
    let room = out.len() - 1;
    let take = bytes.len().min(room);
    out[..take].copy_from_slice(&bytes[..take]);
}

/// Serialise `UHID_CREATE2`.
pub fn create2(info: &DeviceInfo, descriptor: &[u8], out: &mut [u8; EVENT_LEN]) {
    assert!(
        descriptor.len() <= DATA_MAX,
        "report descriptor exceeds HID_MAX_DESCRIPTOR_SIZE"
    );
    out.fill(0);
    out[0..4].copy_from_slice(&(EventType::Create2 as u32).to_ne_bytes());

    let body = &mut out[4..];
    put_str(&mut body[0..NAME_LEN], &info.name);
    put_str(&mut body[NAME_LEN..NAME_LEN + PHYS_LEN], &info.phys);
    let uniq_at = NAME_LEN + PHYS_LEN;
    put_str(&mut body[uniq_at..uniq_at + UNIQ_LEN], &info.uniq);

    let mut cursor = uniq_at + UNIQ_LEN;
    body[cursor..cursor + 2].copy_from_slice(&(descriptor.len() as u16).to_ne_bytes());
    cursor += 2;
    body[cursor..cursor + 2].copy_from_slice(&info.bus.to_ne_bytes());
    cursor += 2;
    for value in [info.vendor, info.product, info.version, info.country] {
        body[cursor..cursor + 4].copy_from_slice(&value.to_ne_bytes());
        cursor += 4;
    }
    body[cursor..cursor + descriptor.len()].copy_from_slice(descriptor);
}

/// Serialise `UHID_INPUT2`, which carries one report to the kernel.
///
/// Only the bytes actually used are written, so this stays cheap enough for the
/// hot path: the buffer is owned by the caller and reused.
pub fn input2(report: &[u8], out: &mut [u8; EVENT_LEN]) -> usize {
    debug_assert!(report.len() <= DATA_MAX);
    out[0..4].copy_from_slice(&(EventType::Input2 as u32).to_ne_bytes());
    out[4..6].copy_from_slice(&(report.len() as u16).to_ne_bytes());
    out[6..6 + report.len()].copy_from_slice(report);
    EVENT_LEN
}

/// Serialise `UHID_GET_REPORT_REPLY`.
///
/// `hid-playstation` reads feature reports during probe and refuses to create
/// the device if they do not answer, so this is mandatory rather than an
/// optional courtesy. A non-zero `err` tells the kernel the report is
/// unavailable, which is honest but makes the driver give up.
///
/// Layout: `{ u32 id; u16 err; u16 size; u8 data[DATA_MAX] }`.
pub fn get_report_reply(id: u32, err: u16, data: &[u8], out: &mut [u8; EVENT_LEN]) {
    debug_assert!(data.len() <= DATA_MAX);
    out.fill(0);
    out[0..4].copy_from_slice(&(EventType::GetReportReply as u32).to_ne_bytes());
    out[4..8].copy_from_slice(&id.to_ne_bytes());
    out[8..10].copy_from_slice(&err.to_ne_bytes());
    out[10..12].copy_from_slice(&(data.len() as u16).to_ne_bytes());
    out[12..12 + data.len()].copy_from_slice(data);
}

/// Serialise `UHID_SET_REPORT_REPLY`.
///
/// Layout: `{ u32 id; u16 err }`.
pub fn set_report_reply(id: u32, err: u16, out: &mut [u8; EVENT_LEN]) {
    out.fill(0);
    out[0..4].copy_from_slice(&(EventType::SetReportReply as u32).to_ne_bytes());
    out[4..8].copy_from_slice(&id.to_ne_bytes());
    out[8..10].copy_from_slice(&err.to_ne_bytes());
}

/// Serialise `UHID_DESTROY`.
pub fn destroy(out: &mut [u8; EVENT_LEN]) {
    out.fill(0);
    out[0..4].copy_from_slice(&(EventType::Destroy as u32).to_ne_bytes());
}

/// An event read back from the kernel.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Incoming {
    /// The kernel has bound a driver; the device is live.
    Start,
    /// The driver has gone away.
    Stop,
    /// Userspace opened the device.
    Open,
    /// The last userspace consumer closed it.
    Close,
    /// The host sent an output report: rumble, lights, trigger effects.
    Output { rtype: u8, data: Vec<u8> },
    /// The host wants a feature report answered.
    GetReport { id: u32, rnum: u8, rtype: u8 },
    /// The host wrote a feature report.
    SetReport {
        id: u32,
        rnum: u8,
        rtype: u8,
        data: Vec<u8>,
    },
    /// Something the kernel sent that this version does not model.
    Unknown(u32),
}

/// Parse an event read from `/dev/uhid`.
///
/// Returns `None` only for a read too short to contain a type, which the kernel
/// does not produce; everything else is represented, including event types this
/// build does not handle, so an unexpected event is visible rather than silent.
pub fn parse(bytes: &[u8]) -> Option<Incoming> {
    if bytes.len() < 4 {
        return None;
    }
    let raw = u32::from_ne_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
    let body = &bytes[4..];
    Some(match EventType::from_u32(raw) {
        Some(EventType::Start) => Incoming::Start,
        Some(EventType::Stop) => Incoming::Stop,
        Some(EventType::Open) => Incoming::Open,
        Some(EventType::Close) => Incoming::Close,
        Some(EventType::Output) => {
            // struct uhid_output_req { data[4096]; size u16; rtype u8 }
            if body.len() < DATA_MAX + 3 {
                return Some(Incoming::Unknown(raw));
            }
            let size = u16::from_ne_bytes([body[DATA_MAX], body[DATA_MAX + 1]]) as usize;
            let size = size.min(DATA_MAX);
            Incoming::Output {
                rtype: body[DATA_MAX + 2],
                data: body[..size].to_vec(),
            }
        }
        Some(EventType::GetReport) => {
            if body.len() < 6 {
                return Some(Incoming::Unknown(raw));
            }
            Incoming::GetReport {
                id: u32::from_ne_bytes([body[0], body[1], body[2], body[3]]),
                rnum: body[4],
                rtype: body[5],
            }
        }
        Some(EventType::SetReport) => {
            if body.len() < 8 {
                return Some(Incoming::Unknown(raw));
            }
            let size = u16::from_ne_bytes([body[6], body[7]]) as usize;
            let size = size.min(body.len().saturating_sub(8)).min(DATA_MAX);
            Incoming::SetReport {
                id: u32::from_ne_bytes([body[0], body[1], body[2], body[3]]),
                rnum: body[4],
                rtype: body[5],
                data: body[8..8 + size].to_vec(),
            }
        }
        _ => Incoming::Unknown(raw),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn info() -> DeviceInfo {
        DeviceInfo {
            name: "DualSense Wireless Controller".into(),
            phys: "ds5bridge".into(),
            uniq: "a0:fa:9c:35:29:6f".into(),
            bus: BUS_USB,
            vendor: 0x054C,
            product: 0x0CE6,
            version: 0x0100,
            country: 0,
        }
    }

    #[test]
    fn create2_places_every_field_where_the_kernel_expects_it() {
        let descriptor = [0xAAu8; 289];
        let mut event = [0u8; EVENT_LEN];
        create2(&info(), &descriptor, &mut event);

        assert_eq!(
            u32::from_ne_bytes(event[0..4].try_into().unwrap()),
            EventType::Create2 as u32
        );
        assert_eq!(&event[4..4 + 9], b"DualSense");
        let uniq_at = 4 + NAME_LEN + PHYS_LEN;
        assert_eq!(&event[uniq_at..uniq_at + 17], b"a0:fa:9c:35:29:6f");

        let mut cursor = 4 + NAME_LEN + PHYS_LEN + UNIQ_LEN;
        assert_eq!(
            u16::from_ne_bytes(event[cursor..cursor + 2].try_into().unwrap()),
            289
        );
        cursor += 2;
        assert_eq!(
            u16::from_ne_bytes(event[cursor..cursor + 2].try_into().unwrap()),
            BUS_USB
        );
        cursor += 2;
        assert_eq!(
            u32::from_ne_bytes(event[cursor..cursor + 4].try_into().unwrap()),
            0x054C
        );
        cursor += 4;
        assert_eq!(
            u32::from_ne_bytes(event[cursor..cursor + 4].try_into().unwrap()),
            0x0CE6
        );

        let rd_at = 4 + CREATE2_FIXED;
        assert_eq!(event[rd_at], 0xAA);
        assert_eq!(event[rd_at + 288], 0xAA);
        assert_eq!(
            event[rd_at + 289],
            0,
            "descriptor must not run past its length"
        );
    }

    #[test]
    fn strings_are_nul_terminated_even_when_too_long() {
        let mut long = info();
        long.name = "x".repeat(500);
        let mut event = [0u8; EVENT_LEN];
        create2(&long, &[0u8; 4], &mut event);
        assert_eq!(event[4 + NAME_LEN - 1], 0, "field must stay terminated");
    }

    #[test]
    fn input2_carries_the_report_and_its_length() {
        let report = [0x01u8, 0x11, 0x22, 0x33];
        let mut event = [0u8; EVENT_LEN];
        let written = input2(&report, &mut event);
        assert_eq!(written, EVENT_LEN);
        assert_eq!(
            u32::from_ne_bytes(event[0..4].try_into().unwrap()),
            EventType::Input2 as u32
        );
        assert_eq!(u16::from_ne_bytes(event[4..6].try_into().unwrap()), 4);
        assert_eq!(&event[6..10], &report);
    }

    #[test]
    fn parses_the_lifecycle_events() {
        for (raw, expected) in [
            (EventType::Start as u32, Incoming::Start),
            (EventType::Stop as u32, Incoming::Stop),
            (EventType::Open as u32, Incoming::Open),
            (EventType::Close as u32, Incoming::Close),
        ] {
            let mut bytes = vec![0u8; EVENT_LEN];
            bytes[0..4].copy_from_slice(&raw.to_ne_bytes());
            assert_eq!(parse(&bytes), Some(expected));
        }
    }

    #[test]
    fn parses_an_output_report() {
        let mut bytes = vec![0u8; EVENT_LEN];
        bytes[0..4].copy_from_slice(&(EventType::Output as u32).to_ne_bytes());
        bytes[4] = 0x02;
        bytes[5] = 0xFF;
        bytes[4 + DATA_MAX..4 + DATA_MAX + 2].copy_from_slice(&2u16.to_ne_bytes());
        bytes[4 + DATA_MAX + 2] = 1;
        assert_eq!(
            parse(&bytes),
            Some(Incoming::Output {
                rtype: 1,
                data: vec![0x02, 0xFF]
            })
        );
    }

    #[test]
    fn an_oversized_length_cannot_read_past_the_buffer() {
        let mut bytes = vec![0u8; EVENT_LEN];
        bytes[0..4].copy_from_slice(&(EventType::Output as u32).to_ne_bytes());
        bytes[4 + DATA_MAX..4 + DATA_MAX + 2].copy_from_slice(&0xFFFFu16.to_ne_bytes());
        let Some(Incoming::Output { data, .. }) = parse(&bytes) else {
            panic!("expected an output event");
        };
        assert_eq!(data.len(), DATA_MAX, "clamped to the field size");
    }

    #[test]
    fn get_report_reply_carries_id_and_payload() {
        let mut event = [0u8; EVENT_LEN];
        let data = [0x09u8, 0xAA, 0xBB];
        get_report_reply(0x1234, 0, &data, &mut event);
        assert_eq!(
            u32::from_ne_bytes(event[0..4].try_into().unwrap()),
            EventType::GetReportReply as u32
        );
        assert_eq!(u32::from_ne_bytes(event[4..8].try_into().unwrap()), 0x1234);
        assert_eq!(u16::from_ne_bytes(event[8..10].try_into().unwrap()), 0);
        assert_eq!(u16::from_ne_bytes(event[10..12].try_into().unwrap()), 3);
        assert_eq!(&event[12..15], &data);
    }

    #[test]
    fn a_refusal_reply_carries_the_error_and_no_data() {
        let mut event = [0u8; EVENT_LEN];
        get_report_reply(7, 5, &[], &mut event);
        assert_eq!(u16::from_ne_bytes(event[8..10].try_into().unwrap()), 5);
        assert_eq!(u16::from_ne_bytes(event[10..12].try_into().unwrap()), 0);
    }

    #[test]
    fn unknown_events_are_reported_rather_than_dropped() {
        let mut bytes = vec![0u8; EVENT_LEN];
        bytes[0..4].copy_from_slice(&999u32.to_ne_bytes());
        assert_eq!(parse(&bytes), Some(Incoming::Unknown(999)));
        assert_eq!(parse(&[1, 2]), None);
    }
}
