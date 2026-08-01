//! Host-visible USB contracts for the native ds5bridge backend.
//!
//! This crate does not register a gadget.  It keeps the measured wired
//! DualSense descriptors in a userspace model so composition and qualification
//! code can reject drift before Sony identity is exposed.

use std::collections::BTreeMap;
use std::fmt;

/// The wired DualSense HID report descriptor, captured verbatim from a
/// physical controller connected over USB.
pub const WIRED_REPORT_DESCRIPTOR: [u8; 289] = [
    0x05, 0x01, 0x09, 0x05, 0xA1, 0x01, 0x85, 0x01, 0x09, 0x30, 0x09, 0x31, 0x09, 0x32, 0x09, 0x35,
    0x09, 0x33, 0x09, 0x34, 0x15, 0x00, 0x26, 0xFF, 0x00, 0x75, 0x08, 0x95, 0x06, 0x81, 0x02, 0x06,
    0x00, 0xFF, 0x09, 0x20, 0x95, 0x01, 0x81, 0x02, 0x05, 0x01, 0x09, 0x39, 0x15, 0x00, 0x25, 0x07,
    0x35, 0x00, 0x46, 0x3B, 0x01, 0x65, 0x14, 0x75, 0x04, 0x95, 0x01, 0x81, 0x42, 0x65, 0x00, 0x05,
    0x09, 0x19, 0x01, 0x29, 0x0F, 0x15, 0x00, 0x25, 0x01, 0x75, 0x01, 0x95, 0x0F, 0x81, 0x02, 0x06,
    0x00, 0xFF, 0x09, 0x21, 0x95, 0x0D, 0x81, 0x02, 0x06, 0x00, 0xFF, 0x09, 0x22, 0x15, 0x00, 0x26,
    0xFF, 0x00, 0x75, 0x08, 0x95, 0x34, 0x81, 0x02, 0x85, 0x02, 0x09, 0x23, 0x95, 0x2F, 0x91, 0x02,
    0x85, 0x05, 0x09, 0x33, 0x95, 0x28, 0xB1, 0x02, 0x85, 0x08, 0x09, 0x34, 0x95, 0x2F, 0xB1, 0x02,
    0x85, 0x09, 0x09, 0x24, 0x95, 0x13, 0xB1, 0x02, 0x85, 0x0A, 0x09, 0x25, 0x95, 0x1A, 0xB1, 0x02,
    0x85, 0x0B, 0x09, 0x41, 0x95, 0x29, 0xB1, 0x02, 0x85, 0x0C, 0x09, 0x42, 0x95, 0x29, 0xB1, 0x02,
    0x85, 0x20, 0x09, 0x26, 0x95, 0x3F, 0xB1, 0x02, 0x85, 0x21, 0x09, 0x27, 0x95, 0x04, 0xB1, 0x02,
    0x85, 0x22, 0x09, 0x40, 0x95, 0x3F, 0xB1, 0x02, 0x85, 0x80, 0x09, 0x28, 0x95, 0x3F, 0xB1, 0x02,
    0x85, 0x81, 0x09, 0x29, 0x95, 0x3F, 0xB1, 0x02, 0x85, 0x82, 0x09, 0x2A, 0x95, 0x09, 0xB1, 0x02,
    0x85, 0x83, 0x09, 0x2B, 0x95, 0x3F, 0xB1, 0x02, 0x85, 0x84, 0x09, 0x2C, 0x95, 0x3F, 0xB1, 0x02,
    0x85, 0x85, 0x09, 0x2D, 0x95, 0x02, 0xB1, 0x02, 0x85, 0xA0, 0x09, 0x2E, 0x95, 0x01, 0xB1, 0x02,
    0x85, 0xE0, 0x09, 0x2F, 0x95, 0x3F, 0xB1, 0x02, 0x85, 0xF0, 0x09, 0x30, 0x95, 0x3F, 0xB1, 0x02,
    0x85, 0xF1, 0x09, 0x31, 0x95, 0x3F, 0xB1, 0x02, 0x85, 0xF2, 0x09, 0x32, 0x95, 0x0F, 0xB1, 0x02,
    0x85, 0xF4, 0x09, 0x35, 0x95, 0x3F, 0xB1, 0x02, 0x85, 0xF5, 0x09, 0x36, 0x95, 0x03, 0xB1, 0x02,
    0xC0,
];

/// Controller-derived feature reports required by `hid-playstation`.
pub mod feature {
    pub const PAIRING_INFO: u8 = 0x09;
    pub const PAIRING_INFO_LEN: usize = 20;
    pub const CALIBRATION: u8 = 0x05;
    pub const CALIBRATION_LEN: usize = 41;
    pub const FIRMWARE_INFO: u8 = 0x20;
    pub const FIRMWARE_INFO_LEN: usize = 64;

    pub const REQUIRED: [(u8, usize); 3] = [
        (PAIRING_INFO, PAIRING_INFO_LEN),
        (FIRMWARE_INFO, FIRMWARE_INFO_LEN),
        (CALIBRATION, CALIBRATION_LEN),
    ];

    pub const PAIRING_INFO_MAC: std::ops::Range<usize> = 1..7;

    pub fn derive_virtual_mac(pairing_info: &mut [u8]) {
        const LOCALLY_ADMINISTERED: u8 = 0x02;
        if let Some(most_significant) = pairing_info.get_mut(PAIRING_INFO_MAC.end - 1) {
            *most_significant ^= LOCALLY_ADMINISTERED;
        }
    }

    pub fn read_mac(pairing_info: &[u8]) -> Option<String> {
        let mac = pairing_info.get(PAIRING_INFO_MAC)?;
        Some(format!(
            "{:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x}",
            mac[5], mac[4], mac[3], mac[2], mac[1], mac[0]
        ))
    }
}

pub const USB_DEVICE_DESCRIPTOR_LENGTH: usize = 18;
pub const USB_CONFIGURATION_DESCRIPTOR_LENGTH: usize = 227;
pub const USB_DEVICE_AND_CONFIGURATION_LENGTH: usize =
    USB_DEVICE_DESCRIPTOR_LENGTH + USB_CONFIGURATION_DESCRIPTOR_LENGTH;

pub const NATIVE_DESCRIPTOR_SHA256: &str =
    "8575effbce04e66d452ef0219fce7f9eee96fc8d6dc554b5199c1676f8eeb935";
pub const NATIVE_HID_REPORT_SHA256: &str =
    "4f48767516627510521512af13c20a064877465122b7bcc7cac1f3b608d37994";
/// Device plus active configuration exposed by ds5bridge.
///
/// It differs from the physical capture only in HID interrupt-IN `bInterval`:
/// the bridge advertises a 1 ms ceiling so runtime polling gears can change
/// without disconnecting and re-enumerating the composite device.
pub const BRIDGE_DESCRIPTOR_SHA256: &str =
    "b78c32dd8f23aaf972c2da205173f49c047aa0cfd185671785bded67c1a99eca";

/// Runtime HID input delivery policy. Fixed modes repeat the newest complete
/// controller state at the selected host cadence; realtime forwards each fresh
/// Bluetooth state once and NAKs host polls when no new state is available.
#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq)]
pub enum HidPollMode {
    Fixed250,
    Fixed500,
    #[default]
    Realtime,
}

impl HidPollMode {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Fixed250 => "250",
            Self::Fixed500 => "500",
            Self::Realtime => "realtime",
        }
    }

    pub const fn code(self) -> u8 {
        match self {
            Self::Fixed250 => 0,
            Self::Fixed500 => 1,
            Self::Realtime => 2,
        }
    }

    pub const fn from_code(code: u8) -> Option<Self> {
        match code {
            0 => Some(Self::Fixed250),
            1 => Some(Self::Fixed500),
            2 => Some(Self::Realtime),
            _ => None,
        }
    }
}

impl std::fmt::Display for HidPollMode {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(self.as_str())
    }
}

impl std::str::FromStr for HidPollMode {
    type Err = ();

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value {
            "250" => Ok(Self::Fixed250),
            "500" => Ok(Self::Fixed500),
            "realtime" => Ok(Self::Realtime),
            _ => Err(()),
        }
    }
}

pub const DEFAULT_HID_POLL_MODE: HidPollMode = HidPollMode::Realtime;
pub const HID_POLL_MODE_CHOICES: [HidPollMode; 3] = [
    HidPollMode::Fixed250,
    HidPollMode::Fixed500,
    HidPollMode::Realtime,
];

pub const FUNCTIONFS_DESCRIPTORS_MAGIC_V2: u32 = 3;
pub const FUNCTIONFS_STRINGS_MAGIC: u32 = 2;
pub const FUNCTIONFS_HAS_FS_DESC: u32 = 1;
pub const FUNCTIONFS_HAS_HS_DESC: u32 = 2;
pub const FUNCTIONFS_VIRTUAL_ADDR: u32 = 16;
pub const FUNCTIONFS_HID_DESCRIPTOR_COUNT: u32 = 4;
pub const HID_FUNCTION_DESCRIPTOR_LENGTH: usize = 32;
pub const HID_MAX_REPORT_LENGTH: usize = 64;

/// Feature reports declared by the measured native USB HID descriptor.
///
/// Lengths include the report id.  This table is the shared contract used by
/// the Bluetooth hook, the native FunctionFS service and the baseline
/// collector; keeping private copies in each transport lets support drift
/// without changing the descriptor applications actually inspect.
pub const NATIVE_FEATURE_REPORTS: [(u8, usize); 22] = [
    (0x05, 41),
    (0x08, 48),
    (0x09, 20),
    (0x0a, 27),
    (0x0b, 42),
    (0x0c, 42),
    (0x20, 64),
    (0x21, 5),
    (0x22, 64),
    (0x80, 64),
    (0x81, 64),
    (0x82, 10),
    (0x83, 64),
    (0x84, 64),
    (0x85, 3),
    (0xa0, 2),
    (0xe0, 64),
    (0xf0, 64),
    (0xf1, 64),
    (0xf2, 16),
    (0xf4, 64),
    (0xf5, 4),
];

pub fn native_feature_length(report_id: u8) -> Option<usize> {
    NATIVE_FEATURE_REPORTS
        .iter()
        .find_map(|(id, length)| (*id == report_id).then_some(*length))
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct UsbIdentity {
    pub vendor_id: u16,
    pub product_id: u16,
    pub device_release: u16,
    pub manufacturer: &'static str,
    pub product: &'static str,
}

pub const NATIVE_IDENTITY: UsbIdentity = UsbIdentity {
    vendor_id: 0x054c,
    product_id: 0x0ce6,
    device_release: 0x0100,
    manufacturer: "Sony Interactive Entertainment",
    product: "DualSense Wireless Controller",
};

/// Non-Sony identity used by explicit development and qualification sessions.
pub const DEVELOPMENT_IDENTITY: UsbIdentity = UsbIdentity {
    vendor_id: 0x1d6b,
    product_id: 0x0109,
    device_release: 0x0800,
    manufacturer: "ds5bridge project",
    product: "DS5Bridge native topology fixture",
};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct EndpointContract {
    pub address: u8,
    pub attributes: u8,
    pub max_packet_size: u16,
    pub interval: u8,
}

pub const NATIVE_ENDPOINTS: [EndpointContract; 4] = [
    EndpointContract {
        address: 0x01,
        attributes: 0x09,
        max_packet_size: 392,
        interval: 4,
    },
    EndpointContract {
        address: 0x82,
        attributes: 0x05,
        max_packet_size: 196,
        interval: 4,
    },
    EndpointContract {
        address: 0x84,
        attributes: 0x03,
        max_packet_size: 64,
        interval: 6,
    },
    EndpointContract {
        address: 0x03,
        attributes: 0x03,
        max_packet_size: 64,
        interval: 6,
    },
];

pub const BRIDGE_ENDPOINTS: [EndpointContract; 4] = [
    NATIVE_ENDPOINTS[0],
    NATIVE_ENDPOINTS[1],
    EndpointContract {
        address: 0x84,
        attributes: 0x03,
        max_packet_size: 64,
        // At high speed bInterval=4 means 2^(4-1) microframes, or 1 ms.
        interval: 4,
    },
    NATIVE_ENDPOINTS[3],
];

/// The native active high-speed configuration, beginning with its nine-byte
/// configuration descriptor.  These bytes were identical on both measured
/// DualSense hardware revisions.
pub const NATIVE_CONFIGURATION_DESCRIPTOR: [u8; USB_CONFIGURATION_DESCRIPTOR_LENGTH] = [
    0x09, 0x02, 0xE3, 0x00, 0x04, 0x01, 0x00, 0xC0, 0xFA, 0x09, 0x04, 0x00, 0x00, 0x00, 0x01, 0x01,
    0x00, 0x00, 0x0A, 0x24, 0x01, 0x00, 0x01, 0x49, 0x00, 0x02, 0x01, 0x02, 0x0C, 0x24, 0x02, 0x01,
    0x01, 0x01, 0x06, 0x04, 0x33, 0x00, 0x00, 0x00, 0x0C, 0x24, 0x06, 0x02, 0x01, 0x01, 0x03, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x09, 0x24, 0x03, 0x03, 0x01, 0x03, 0x04, 0x02, 0x00, 0x0C, 0x24, 0x02,
    0x04, 0x02, 0x04, 0x03, 0x02, 0x03, 0x00, 0x00, 0x00, 0x09, 0x24, 0x06, 0x05, 0x04, 0x01, 0x03,
    0x00, 0x00, 0x09, 0x24, 0x03, 0x06, 0x01, 0x01, 0x01, 0x05, 0x00, 0x09, 0x04, 0x01, 0x00, 0x00,
    0x01, 0x02, 0x00, 0x00, 0x09, 0x04, 0x01, 0x01, 0x01, 0x01, 0x02, 0x00, 0x00, 0x07, 0x24, 0x01,
    0x01, 0x01, 0x01, 0x00, 0x0B, 0x24, 0x02, 0x01, 0x04, 0x02, 0x10, 0x01, 0x80, 0xBB, 0x00, 0x09,
    0x05, 0x01, 0x09, 0x88, 0x01, 0x04, 0x00, 0x00, 0x07, 0x25, 0x01, 0x00, 0x00, 0x00, 0x00, 0x09,
    0x04, 0x02, 0x00, 0x00, 0x01, 0x02, 0x00, 0x00, 0x09, 0x04, 0x02, 0x01, 0x01, 0x01, 0x02, 0x00,
    0x00, 0x07, 0x24, 0x01, 0x06, 0x01, 0x01, 0x00, 0x0B, 0x24, 0x02, 0x01, 0x02, 0x02, 0x10, 0x01,
    0x80, 0xBB, 0x00, 0x09, 0x05, 0x82, 0x05, 0xC4, 0x00, 0x04, 0x00, 0x00, 0x07, 0x25, 0x01, 0x00,
    0x00, 0x00, 0x00, 0x09, 0x04, 0x03, 0x00, 0x02, 0x03, 0x00, 0x00, 0x00, 0x09, 0x21, 0x11, 0x01,
    0x00, 0x01, 0x22, 0x21, 0x01, 0x07, 0x05, 0x84, 0x03, 0x40, 0x00, 0x06, 0x07, 0x05, 0x03, 0x03,
    0x40, 0x00, 0x06,
];

const BRIDGE_HID_IN_INTERVAL_OFFSET: usize =
    USB_CONFIGURATION_DESCRIPTOR_LENGTH - HID_FUNCTION_DESCRIPTOR_LENGTH + 24;

pub const BRIDGE_CONFIGURATION_DESCRIPTOR: [u8; USB_CONFIGURATION_DESCRIPTOR_LENGTH] = {
    let mut descriptor = NATIVE_CONFIGURATION_DESCRIPTOR;
    descriptor[BRIDGE_HID_IN_INTERVAL_OFFSET] = 4;
    descriptor
};

/// FunctionFS descriptors use function-local interface zero.  ConfigFS links
/// the UAC1 function first, so FunctionFS remaps this interface to native
/// interface three while preserving the requested endpoint addresses.
/// FunctionFS HID descriptors used by the bridge at both full and high speed.
/// The project UDC is high-speed, where `bInterval=4` requests one interrupt
/// service opportunity every 1 ms. Runtime fixed-rate gears or fresh-report
/// delivery can change without altering this advertised ceiling.
pub const FUNCTIONFS_HID_DESCRIPTORS: [u8; HID_FUNCTION_DESCRIPTOR_LENGTH] = [
    0x09, 0x04, 0x00, 0x00, 0x02, 0x03, 0x00, 0x00, 0x00, 0x09, 0x21, 0x11, 0x01, 0x00, 0x01, 0x22,
    0x21, 0x01, 0x07, 0x05, 0x84, 0x03, 0x40, 0x00, 0x04, 0x07, 0x05, 0x03, 0x03, 0x40, 0x00, 0x06,
];

pub const NATIVE_HID_DESCRIPTOR: [u8; 9] = [9, 0x21, 0x11, 0x01, 0, 1, 0x22, 0x21, 0x01];

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ControlRequest {
    pub request_type: u8,
    pub request: u8,
    pub value: u16,
    pub index: u16,
    pub length: u16,
}

impl ControlRequest {
    pub fn from_usb_bytes(bytes: [u8; 8]) -> Self {
        Self {
            request_type: bytes[0],
            request: bytes[1],
            value: u16::from_le_bytes([bytes[2], bytes[3]]),
            index: u16::from_le_bytes([bytes[4], bytes[5]]),
            length: u16::from_le_bytes([bytes[6], bytes[7]]),
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum HidReportType {
    Input,
    Output,
    Feature,
}

impl HidReportType {
    fn from_u8(value: u8) -> Option<Self> {
        match value {
            1 => Some(Self::Input),
            2 => Some(Self::Output),
            3 => Some(Self::Feature),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum HidControlAction {
    Send(Vec<u8>),
    Receive {
        report_type: HidReportType,
        report_id: u8,
        length: usize,
    },
    Acknowledge,
    Stall,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum FeatureError {
    Empty { report_id: u8 },
    WrongId { report_id: u8, actual: u8 },
    TooLong { report_id: u8, length: usize },
}

impl fmt::Display for FeatureError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Empty { report_id } => {
                write!(formatter, "feature report 0x{report_id:02x} is empty")
            }
            Self::WrongId { report_id, actual } => write!(
                formatter,
                "feature report 0x{report_id:02x} starts with 0x{actual:02x}"
            ),
            Self::TooLong { report_id, length } => write!(
                formatter,
                "feature report 0x{report_id:02x} has {length} bytes; maximum is 64"
            ),
        }
    }
}

impl std::error::Error for FeatureError {}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct HidControlState {
    idle: BTreeMap<u8, u8>,
    protocol: u8,
    features: BTreeMap<u8, Vec<u8>>,
}

impl Default for HidControlState {
    fn default() -> Self {
        Self {
            idle: BTreeMap::new(),
            protocol: 1,
            features: BTreeMap::new(),
        }
    }
}

impl HidControlState {
    pub fn insert_feature(&mut self, report_id: u8, report: &[u8]) -> Result<(), FeatureError> {
        let Some(actual) = report.first().copied() else {
            return Err(FeatureError::Empty { report_id });
        };
        if actual != report_id {
            return Err(FeatureError::WrongId { report_id, actual });
        }
        if report.len() > 64 {
            return Err(FeatureError::TooLong {
                report_id,
                length: report.len(),
            });
        }
        self.features.insert(report_id, report.to_vec());
        Ok(())
    }

    pub fn feature(&self, report_id: u8) -> Option<&[u8]> {
        self.features.get(&report_id).map(Vec::as_slice)
    }

    pub fn handle(&mut self, control: ControlRequest) -> HidControlAction {
        const GET_DESCRIPTOR: u8 = 0x06;
        const GET_REPORT: u8 = 0x01;
        const GET_IDLE: u8 = 0x02;
        const GET_PROTOCOL: u8 = 0x03;
        const SET_REPORT: u8 = 0x09;
        const SET_IDLE: u8 = 0x0a;
        const SET_PROTOCOL: u8 = 0x0b;

        if control.index != 0 {
            return HidControlAction::Stall;
        }

        let limit = control.length as usize;
        match (control.request_type, control.request) {
            (0x81, GET_DESCRIPTOR) => {
                let descriptor = match (control.value >> 8) as u8 {
                    0x21 => NATIVE_HID_DESCRIPTOR.as_slice(),
                    0x22 => WIRED_REPORT_DESCRIPTOR.as_slice(),
                    _ => return HidControlAction::Stall,
                };
                HidControlAction::Send(descriptor[..descriptor.len().min(limit)].to_vec())
            }
            (0xa1, GET_REPORT) => {
                let Some(report_type) = HidReportType::from_u8((control.value >> 8) as u8) else {
                    return HidControlAction::Stall;
                };
                let report_id = control.value as u8;
                if report_type != HidReportType::Feature {
                    return HidControlAction::Stall;
                }
                let Some(report) = self.features.get(&report_id) else {
                    return HidControlAction::Stall;
                };
                HidControlAction::Send(report[..report.len().min(limit)].to_vec())
            }
            (0x21, SET_REPORT) => {
                let Some(report_type) = HidReportType::from_u8((control.value >> 8) as u8) else {
                    return HidControlAction::Stall;
                };
                let report_id = control.value as u8;
                match (report_type, report_id, limit) {
                    // Native interrupt output may also arrive through EP0.
                    (HidReportType::Output, 0x02, 48) => HidControlAction::Receive {
                        report_type,
                        report_id,
                        length: limit,
                    },
                    // Sony's Windows library sends feature 0x08 with command
                    // byte 0x02 while opening a wired DualSense and requires
                    // the control transfer to succeed before it reads
                    // calibration report 0x05. The same payload is a controller
                    // power-off command on the Bluetooth HID control channel,
                    // so the native USB front end must consume it locally
                    // instead of resealing and forwarding it.
                    (HidReportType::Feature, 0x08, 48) => HidControlAction::Receive {
                        report_type,
                        report_id,
                        length: limit,
                    },
                    _ => HidControlAction::Stall,
                }
            }
            (0xa1, GET_IDLE) if limit == 1 => {
                let report_id = control.value as u8;
                HidControlAction::Send(vec![self.idle.get(&report_id).copied().unwrap_or(0)])
            }
            (0x21, SET_IDLE) if limit == 0 => {
                self.idle
                    .insert(control.value as u8, (control.value >> 8) as u8);
                HidControlAction::Acknowledge
            }
            (0xa1, GET_PROTOCOL) if limit == 1 => HidControlAction::Send(vec![self.protocol]),
            (0x21, SET_PROTOCOL) if limit == 0 && control.value <= 1 => {
                self.protocol = control.value as u8;
                HidControlAction::Acknowledge
            }
            _ => HidControlAction::Stall,
        }
    }
}

pub fn functionfs_hid_descriptor_block() -> Vec<u8> {
    let flags = FUNCTIONFS_HAS_FS_DESC | FUNCTIONFS_HAS_HS_DESC | FUNCTIONFS_VIRTUAL_ADDR;
    let length = 12 + 4 + 4 + 2 * FUNCTIONFS_HID_DESCRIPTORS.len();
    let mut bytes = Vec::with_capacity(length);
    bytes.extend_from_slice(&FUNCTIONFS_DESCRIPTORS_MAGIC_V2.to_le_bytes());
    bytes.extend_from_slice(&(length as u32).to_le_bytes());
    bytes.extend_from_slice(&flags.to_le_bytes());
    bytes.extend_from_slice(&FUNCTIONFS_HID_DESCRIPTOR_COUNT.to_le_bytes());
    bytes.extend_from_slice(&FUNCTIONFS_HID_DESCRIPTOR_COUNT.to_le_bytes());
    bytes.extend_from_slice(&FUNCTIONFS_HID_DESCRIPTORS);
    bytes.extend_from_slice(&FUNCTIONFS_HID_DESCRIPTORS);
    bytes
}

pub fn functionfs_empty_strings_block() -> [u8; 16] {
    let mut bytes = [0u8; 16];
    bytes[0..4].copy_from_slice(&FUNCTIONFS_STRINGS_MAGIC.to_le_bytes());
    bytes[4..8].copy_from_slice(&16u32.to_le_bytes());
    bytes
}

pub fn device_descriptor(identity: UsbIdentity) -> [u8; USB_DEVICE_DESCRIPTOR_LENGTH] {
    let vendor = identity.vendor_id.to_le_bytes();
    let product = identity.product_id.to_le_bytes();
    let release = identity.device_release.to_le_bytes();

    [
        18, 1, 0x00, 0x02, 0, 0, 0, 64, vendor[0], vendor[1], product[0], product[1], release[0],
        release[1], 1, 2, 0, 1,
    ]
}

pub fn device_and_configuration(identity: UsbIdentity) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(USB_DEVICE_AND_CONFIGURATION_LENGTH);
    bytes.extend_from_slice(&device_descriptor(identity));
    bytes.extend_from_slice(&NATIVE_CONFIGURATION_DESCRIPTOR);
    bytes
}

/// Host-visible ds5bridge configuration.
pub fn bridge_configuration_descriptor() -> [u8; USB_CONFIGURATION_DESCRIPTOR_LENGTH] {
    BRIDGE_CONFIGURATION_DESCRIPTOR
}

pub fn bridge_device_and_configuration(identity: UsbIdentity) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(USB_DEVICE_AND_CONFIGURATION_LENGTH);
    bytes.extend_from_slice(&device_descriptor(identity));
    bytes.extend_from_slice(&bridge_configuration_descriptor());
    bytes
}

pub fn string_descriptor(index: u8, identity: UsbIdentity) -> Option<Vec<u8>> {
    if index == 0 {
        return Some(vec![4, 3, 0x09, 0x04]);
    }

    let value = match index {
        1 => identity.manufacturer,
        2 => identity.product,
        _ => return None,
    };
    let utf16: Vec<u16> = value.encode_utf16().collect();
    let length = 2usize.checked_add(utf16.len().checked_mul(2)?)?;
    let length = u8::try_from(length).ok()?;
    let mut descriptor = Vec::with_capacity(length as usize);
    descriptor.extend_from_slice(&[length, 3]);
    for code_unit in utf16 {
        descriptor.extend_from_slice(&code_unit.to_le_bytes());
    }
    Some(descriptor)
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct DescriptorRef<'a> {
    pub offset: usize,
    pub descriptor_type: u8,
    pub bytes: &'a [u8],
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum DescriptorError {
    TruncatedHeader {
        offset: usize,
    },
    ZeroLength {
        offset: usize,
    },
    TruncatedDescriptor {
        offset: usize,
        declared: usize,
        remaining: usize,
    },
}

impl fmt::Display for DescriptorError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TruncatedHeader { offset } => {
                write!(formatter, "descriptor header is truncated at byte {offset}")
            }
            Self::ZeroLength { offset } => {
                write!(formatter, "descriptor at byte {offset} has zero length")
            }
            Self::TruncatedDescriptor {
                offset,
                declared,
                remaining,
            } => write!(
                formatter,
                "descriptor at byte {offset} declares {declared} bytes with only {remaining} remaining"
            ),
        }
    }
}

impl std::error::Error for DescriptorError {}

pub struct DescriptorIter<'a> {
    bytes: &'a [u8],
    offset: usize,
}

impl<'a> DescriptorIter<'a> {
    pub fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, offset: 0 }
    }
}

impl<'a> Iterator for DescriptorIter<'a> {
    type Item = Result<DescriptorRef<'a>, DescriptorError>;

    fn next(&mut self) -> Option<Self::Item> {
        if self.offset == self.bytes.len() {
            return None;
        }
        if self.bytes.len() - self.offset < 2 {
            let offset = self.offset;
            self.offset = self.bytes.len();
            return Some(Err(DescriptorError::TruncatedHeader { offset }));
        }

        let offset = self.offset;
        let length = self.bytes[offset] as usize;
        if length == 0 {
            self.offset = self.bytes.len();
            return Some(Err(DescriptorError::ZeroLength { offset }));
        }
        let remaining = self.bytes.len() - offset;
        if length > remaining {
            self.offset = self.bytes.len();
            return Some(Err(DescriptorError::TruncatedDescriptor {
                offset,
                declared: length,
                remaining,
            }));
        }

        let bytes = &self.bytes[offset..offset + length];
        self.offset += length;
        Some(Ok(DescriptorRef {
            offset,
            descriptor_type: bytes[1],
            bytes,
        }))
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DescriptorMismatch {
    pub offset: usize,
    pub expected: Option<u8>,
    pub actual: Option<u8>,
}

pub fn compare_native_device_and_configuration(actual: &[u8]) -> Result<(), DescriptorMismatch> {
    let expected = device_and_configuration(NATIVE_IDENTITY);
    let shared = actual.len().min(expected.len());
    for offset in 0..shared {
        if actual[offset] != expected[offset] {
            return Err(DescriptorMismatch {
                offset,
                expected: Some(expected[offset]),
                actual: Some(actual[offset]),
            });
        }
    }
    if actual.len() != expected.len() {
        return Err(DescriptorMismatch {
            offset: shared,
            expected: expected.get(shared).copied(),
            actual: actual.get(shared).copied(),
        });
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use sha2::{Digest, Sha256};

    fn sha256_hex(bytes: &[u8]) -> String {
        format!("{:x}", Sha256::digest(bytes))
    }

    #[test]
    fn native_bytes_match_the_physical_capture() {
        let bytes = device_and_configuration(NATIVE_IDENTITY);
        assert_eq!(bytes.len(), USB_DEVICE_AND_CONFIGURATION_LENGTH);
        assert_eq!(sha256_hex(&bytes), NATIVE_DESCRIPTOR_SHA256);
        assert_eq!(
            sha256_hex(&WIRED_REPORT_DESCRIPTOR),
            NATIVE_HID_REPORT_SHA256
        );
    }

    #[test]
    fn bridge_bytes_change_only_the_hid_in_poll_ceiling() {
        let bytes = bridge_device_and_configuration(NATIVE_IDENTITY);
        assert_eq!(bytes.len(), USB_DEVICE_AND_CONFIGURATION_LENGTH);
        assert_eq!(sha256_hex(&bytes), BRIDGE_DESCRIPTOR_SHA256);
        let native = device_and_configuration(NATIVE_IDENTITY);
        let differences: Vec<_> = bytes
            .iter()
            .zip(&native)
            .enumerate()
            .filter_map(|(index, (bridge, native))| (bridge != native).then_some(index))
            .collect();
        assert_eq!(
            differences,
            [USB_DEVICE_DESCRIPTOR_LENGTH + BRIDGE_HID_IN_INTERVAL_OFFSET]
        );
    }

    #[test]
    fn native_feature_contract_has_unique_ids_and_descriptor_lengths() {
        let ids: std::collections::BTreeSet<_> =
            NATIVE_FEATURE_REPORTS.iter().map(|(id, _)| *id).collect();
        assert_eq!(ids.len(), NATIVE_FEATURE_REPORTS.len());
        assert!(NATIVE_FEATURE_REPORTS
            .iter()
            .all(|(id, length)| native_feature_length(*id) == Some(*length)));
        assert!(NATIVE_FEATURE_REPORTS
            .iter()
            .all(|(_, length)| *length <= HID_MAX_REPORT_LENGTH));
        assert_eq!(native_feature_length(0x06), None);
    }

    #[test]
    fn descriptor_sequence_is_complete_and_well_formed() {
        let descriptors: Vec<_> = DescriptorIter::new(&NATIVE_CONFIGURATION_DESCRIPTOR)
            .collect::<Result<_, _>>()
            .unwrap();
        assert_eq!(descriptors.first().unwrap().offset, 0);
        assert_eq!(descriptors.last().unwrap().offset, 220);
        assert_eq!(descriptors.last().unwrap().bytes.len(), 7);

        let interfaces: Vec<_> = descriptors
            .iter()
            .filter(|descriptor| descriptor.descriptor_type == 4)
            .map(|descriptor| (descriptor.bytes[2], descriptor.bytes[3]))
            .collect();
        assert_eq!(interfaces, [(0, 0), (1, 0), (1, 1), (2, 0), (2, 1), (3, 0)]);

        let endpoints: Vec<_> = descriptors
            .iter()
            .filter(|descriptor| descriptor.descriptor_type == 5)
            .map(|descriptor| EndpointContract {
                address: descriptor.bytes[2],
                attributes: descriptor.bytes[3],
                max_packet_size: u16::from_le_bytes([descriptor.bytes[4], descriptor.bytes[5]]),
                interval: descriptor.bytes[6],
            })
            .collect();
        assert_eq!(endpoints, NATIVE_ENDPOINTS);
    }

    #[test]
    fn functionfs_hid_advertises_the_fast_ceiling_without_changing_output() {
        let mut remapped = FUNCTIONFS_HID_DESCRIPTORS;
        remapped[2] = 3;
        assert_eq!(remapped[24], 4, "bridge high-speed interrupt IN is 1 ms");
        assert_eq!(remapped[31], 6, "native high-speed interrupt OUT is 4 ms");
        assert_eq!(
            remapped,
            BRIDGE_CONFIGURATION_DESCRIPTOR
                [USB_CONFIGURATION_DESCRIPTOR_LENGTH - HID_FUNCTION_DESCRIPTOR_LENGTH..]
        );

        let block = functionfs_hid_descriptor_block();
        assert_eq!(block.len(), 84);
        assert_eq!(u32::from_le_bytes(block[0..4].try_into().unwrap()), 3);
        assert_eq!(u32::from_le_bytes(block[4..8].try_into().unwrap()), 84);
        assert_eq!(u32::from_le_bytes(block[8..12].try_into().unwrap()), 19);
        assert_eq!(u32::from_le_bytes(block[12..16].try_into().unwrap()), 4);
        assert_eq!(u32::from_le_bytes(block[16..20].try_into().unwrap()), 4);
        assert_eq!(&block[20..52], &FUNCTIONFS_HID_DESCRIPTORS);
        assert_eq!(&block[52..84], &FUNCTIONFS_HID_DESCRIPTORS);
        assert_eq!(
            functionfs_empty_strings_block(),
            [2, 0, 0, 0, 16, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]
        );
    }

    #[test]
    fn hid_control_state_serves_descriptors_and_cached_features() {
        let mut state = HidControlState::default();
        let mut feature = vec![0x09; 20];
        feature[1] = 0x5a;
        state.insert_feature(0x09, &feature).unwrap();

        assert_eq!(
            state.handle(ControlRequest {
                request_type: 0x81,
                request: 6,
                value: 0x2200,
                index: 0,
                length: 64,
            }),
            HidControlAction::Send(WIRED_REPORT_DESCRIPTOR[..64].to_vec())
        );
        assert_eq!(
            state.handle(ControlRequest {
                request_type: 0xa1,
                request: 1,
                value: 0x0309,
                index: 0,
                length: 64,
            }),
            HidControlAction::Send(feature)
        );
        assert_eq!(
            state.handle(ControlRequest {
                request_type: 0xa1,
                request: 1,
                value: 0x0320,
                index: 0,
                length: 64,
            }),
            HidControlAction::Stall
        );
    }

    #[test]
    fn hid_idle_protocol_and_out_reports_have_explicit_actions() {
        let mut state = HidControlState::default();
        assert_eq!(
            state.handle(ControlRequest {
                request_type: 0x21,
                request: 10,
                value: 0x7f01,
                index: 0,
                length: 0,
            }),
            HidControlAction::Acknowledge
        );
        assert_eq!(
            state.handle(ControlRequest {
                request_type: 0xa1,
                request: 2,
                value: 0x0001,
                index: 0,
                length: 1,
            }),
            HidControlAction::Send(vec![0x7f])
        );
        assert_eq!(
            state.handle(ControlRequest {
                request_type: 0x21,
                request: 11,
                value: 0,
                index: 0,
                length: 0,
            }),
            HidControlAction::Acknowledge
        );
        assert_eq!(
            state.handle(ControlRequest {
                request_type: 0xa1,
                request: 3,
                value: 0,
                index: 0,
                length: 1,
            }),
            HidControlAction::Send(vec![0])
        );
        assert_eq!(
            state.handle(ControlRequest {
                request_type: 0x21,
                request: 9,
                value: 0x0202,
                index: 0,
                length: 48,
            }),
            HidControlAction::Receive {
                report_type: HidReportType::Output,
                report_id: 2,
                length: 48,
            }
        );
    }

    #[test]
    fn oversized_control_reports_are_stalled_before_allocation() {
        let mut state = HidControlState::default();
        for length in [0, 65, u16::MAX] {
            assert_eq!(
                state.handle(ControlRequest {
                    request_type: 0x21,
                    request: 9,
                    value: 0x0202,
                    index: 0,
                    length,
                }),
                HidControlAction::Stall
            );
        }
    }

    #[test]
    fn native_power_control_feature_is_consumed_locally() {
        let mut state = HidControlState::default();
        assert_eq!(
            state.handle(ControlRequest {
                request_type: 0x21,
                request: 9,
                value: 0x0308,
                index: 0,
                length: 48,
            }),
            HidControlAction::Receive {
                report_type: HidReportType::Feature,
                report_id: 0x08,
                length: 48,
            }
        );

        for (value, length) in [(0x0308, 47), (0x0309, 20), (0x0208, 48)] {
            assert_eq!(
                state.handle(ControlRequest {
                    request_type: 0x21,
                    request: 9,
                    value,
                    index: 0,
                    length,
                }),
                HidControlAction::Stall
            );
        }
    }

    #[test]
    fn malformed_feature_cache_entries_are_rejected() {
        let mut state = HidControlState::default();
        assert_eq!(
            state.insert_feature(9, &[]),
            Err(FeatureError::Empty { report_id: 9 })
        );
        assert_eq!(
            state.insert_feature(9, &[8; 20]),
            Err(FeatureError::WrongId {
                report_id: 9,
                actual: 8,
            })
        );
        assert_eq!(
            state.insert_feature(9, &[9; 65]),
            Err(FeatureError::TooLong {
                report_id: 9,
                length: 65,
            })
        );
    }

    #[test]
    fn capture_feature_unit_preserves_the_native_short_layout() {
        let descriptor = DescriptorIter::new(&NATIVE_CONFIGURATION_DESCRIPTOR)
            .collect::<Result<Vec<_>, _>>()
            .unwrap()
            .into_iter()
            .find(|descriptor| descriptor.offset == 73)
            .unwrap();
        assert_eq!(descriptor.bytes, &[9, 0x24, 6, 5, 4, 1, 3, 0, 0]);
    }

    #[test]
    fn development_identity_changes_no_function_descriptor() {
        assert_ne!(
            device_descriptor(DEVELOPMENT_IDENTITY),
            device_descriptor(NATIVE_IDENTITY)
        );
        assert_eq!(
            &device_and_configuration(DEVELOPMENT_IDENTITY)[USB_DEVICE_DESCRIPTOR_LENGTH..],
            NATIVE_CONFIGURATION_DESCRIPTOR
        );
        assert_ne!(DEVELOPMENT_IDENTITY.vendor_id, NATIVE_IDENTITY.vendor_id);
        assert_ne!(DEVELOPMENT_IDENTITY.product_id, NATIVE_IDENTITY.product_id);
    }

    #[test]
    fn native_strings_have_no_serial_descriptor() {
        assert_eq!(
            string_descriptor(0, NATIVE_IDENTITY),
            Some(vec![4, 3, 9, 4])
        );
        assert!(string_descriptor(1, NATIVE_IDENTITY)
            .unwrap()
            .starts_with(&[62, 3]));
        assert!(string_descriptor(2, NATIVE_IDENTITY)
            .unwrap()
            .starts_with(&[60, 3]));
        assert_eq!(string_descriptor(3, NATIVE_IDENTITY), None);
    }

    #[test]
    fn native_comparison_reports_the_first_different_byte() {
        let mut bytes = device_and_configuration(NATIVE_IDENTITY);
        bytes[127] ^= 1;
        assert_eq!(
            compare_native_device_and_configuration(&bytes),
            Err(DescriptorMismatch {
                offset: 127,
                expected: Some(7),
                actual: Some(6),
            })
        );
    }

    #[test]
    fn malformed_descriptors_stop_at_the_fault() {
        assert_eq!(
            DescriptorIter::new(&[0, 4]).next().unwrap(),
            Err(DescriptorError::ZeroLength { offset: 0 })
        );
        assert_eq!(
            DescriptorIter::new(&[9, 4, 0]).next().unwrap(),
            Err(DescriptorError::TruncatedDescriptor {
                offset: 0,
                declared: 9,
                remaining: 3,
            })
        );
    }
}
