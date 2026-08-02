//! Controller-derived state for the native USB backend.
//!
//! BlueZ still owns the Bluetooth link.  The preload hook republishes that
//! link as a private, raw-only UHID transport, so this layer can read exact
//! wired-format input and Feature reports without exposing a second public
//! controller or implementing another Bluetooth stack. Discovery and feature
//! priming are kept independently testable so the final VHCI Sony identity
//! gate remains closed until all controller-specific data is ready.

use std::collections::BTreeMap;
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};

use ds5bridge_core::protocol::{
    INTERNAL_HID_BUS, INTERNAL_HID_PRODUCT, INTERNAL_HID_REPORT_DESCRIPTOR, INTERNAL_HID_VENDOR,
};
use ds5bridge_core::usb::{
    feature, HidControlState, BRIDGE_DESCRIPTOR_SHA256, NATIVE_FEATURE_REPORTS,
    NATIVE_HID_REPORT_SHA256,
};
use ds5bridge_linux_io::hidraw::HidRaw;

pub mod gadget;
mod microphone;
pub mod session;

const UHID_ROOT: &str = "/sys/devices/virtual/misc/uhid";
const SONY_TOKEN_REVISION: &str = "native-low-latency-v2";

/// Explicit capability required by the only code path that exposes Sony's
/// USB identity. It prevents a normal or partially configured session from
/// selecting `054c:0ce6`; controller features are validated separately on
/// every start.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SonyIdentityAuthorization {
    _private: (),
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SonyAuthorizationError;

impl fmt::Display for SonyAuthorizationError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "Sony identity token does not match the current low-latency USB contract"
        )
    }
}

impl std::error::Error for SonyAuthorizationError {}

pub fn sony_identity_token() -> String {
    format!("{SONY_TOKEN_REVISION}:{BRIDGE_DESCRIPTOR_SHA256}:{NATIVE_HID_REPORT_SHA256}")
}

impl SonyIdentityAuthorization {
    pub fn parse(token: &str) -> Result<Self, SonyAuthorizationError> {
        if token == sony_identity_token() {
            Ok(Self { _private: () })
        } else {
            Err(SonyAuthorizationError)
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct HookedController {
    pub sysfs_path: PathBuf,
    pub hidraw_path: PathBuf,
    pub address: String,
}

fn uevent_value<'a>(uevent: &'a str, key: &str) -> Option<&'a str> {
    uevent.lines().find_map(|line| {
        line.strip_prefix(key)
            .and_then(|value| value.strip_prefix('='))
    })
}

fn exactly_one_hidraw(mut paths: Vec<PathBuf>) -> Option<PathBuf> {
    (paths.len() == 1).then(|| paths.remove(0))
}

fn hooked_controller(entry: &Path) -> Option<HookedController> {
    let name = entry.file_name()?.to_str()?;
    let prefix =
        format!("{INTERNAL_HID_BUS:04X}:{INTERNAL_HID_VENDOR:04X}:{INTERNAL_HID_PRODUCT:04X}.");
    if !name.starts_with(&prefix) {
        return None;
    }

    let uevent = fs::read_to_string(entry.join("uevent")).ok()?;
    let expected_id =
        format!("{INTERNAL_HID_BUS:04X}:{INTERNAL_HID_VENDOR:08X}:{INTERNAL_HID_PRODUCT:08X}");
    if uevent_value(&uevent, "HID_ID")? != expected_id {
        return None;
    }
    let address = uevent_value(&uevent, "HID_UNIQ")?
        .trim()
        .to_ascii_lowercase();
    ds5bridge_core::protocol::microphone_socket_name(&address)?;
    let descriptor = fs::read(entry.join("report_descriptor")).ok()?;
    if descriptor != INTERNAL_HID_REPORT_DESCRIPTOR {
        return None;
    }

    let mut hidraw: Vec<_> = fs::read_dir(entry.join("hidraw"))
        .ok()?
        .flatten()
        .filter_map(|node| {
            let name = node.file_name();
            let name = name.to_str()?;
            name.starts_with("hidraw")
                .then(|| Path::new("/dev").join(name))
        })
        .collect();
    hidraw.sort();
    let hidraw_path = exactly_one_hidraw(hidraw)?;

    Some(HookedController {
        sysfs_path: entry.to_owned(),
        hidraw_path,
        address,
    })
}

fn discover_hooked_at(root: &Path) -> Vec<HookedController> {
    let Ok(entries) = fs::read_dir(root) else {
        return Vec::new();
    };
    let mut controllers: Vec<_> = entries
        .flatten()
        .filter_map(|entry| hooked_controller(&entry.path()))
        .collect();
    controllers.sort_by(|left, right| {
        (&left.address, &left.hidraw_path).cmp(&(&right.address, &right.hidraw_path))
    });
    controllers
}

/// Hooked Bluetooth controllers, excluding every physical USB device.
///
/// Requiring UHID ancestry, the private virtual identity and the exact raw-only
/// descriptor makes the transport unambiguous. A physical USB controller and
/// the final VHCI Sony device can never enter this set.
pub fn discover_hooked() -> Vec<HookedController> {
    discover_hooked_at(Path::new(UHID_ROOT))
}

#[derive(Clone, Debug)]
pub struct ControllerFeatures {
    control: HidControlState,
    cached: BTreeMap<u8, Vec<u8>>,
    unavailable: BTreeMap<u8, String>,
    real_mac: String,
    virtual_mac: String,
}

#[derive(Debug, Clone, Eq, PartialEq)]
pub enum FeatureError {
    Required {
        report_id: u8,
        reason: String,
    },
    WrongId {
        report_id: u8,
        actual: Option<u8>,
    },
    WrongLength {
        report_id: u8,
        expected: usize,
        actual: usize,
    },
    InvalidMac,
    Cache {
        report_id: u8,
        reason: String,
    },
}

impl fmt::Display for FeatureError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Required { report_id, reason } => {
                write!(formatter, "required feature 0x{report_id:02x}: {reason}")
            }
            Self::WrongId { report_id, actual } => write!(
                formatter,
                "feature 0x{report_id:02x} returned report id {}",
                actual
                    .map(|id| format!("0x{id:02x}"))
                    .unwrap_or_else(|| "<empty>".into())
            ),
            Self::WrongLength {
                report_id,
                expected,
                actual,
            } => write!(
                formatter,
                "feature 0x{report_id:02x} returned {actual} bytes, expected {expected}"
            ),
            Self::InvalidMac => write!(formatter, "pairing feature 0x09 has no controller MAC"),
            Self::Cache { report_id, reason } => {
                write!(
                    formatter,
                    "cannot cache feature 0x{report_id:02x}: {reason}"
                )
            }
        }
    }
}

impl std::error::Error for FeatureError {}

fn required_feature(report_id: u8) -> bool {
    feature::REQUIRED.iter().any(|(id, _)| *id == report_id)
}

impl ControllerFeatures {
    /// Read every feature declared by the native descriptor.
    ///
    /// Unsupported optional reports remain absent and will be stalled by the
    /// FunctionFS control service.  Calibration, pairing and firmware reports
    /// are mandatory because `hid-playstation` consumes them during probe.
    pub fn read(controller: &mut HidRaw) -> Result<Self, FeatureError> {
        Self::read_with(|id, length| {
            controller
                .feature_report(id, length)
                .map_err(|error| error.to_string())
        })
    }

    fn read_with<F>(mut read: F) -> Result<Self, FeatureError>
    where
        F: FnMut(u8, usize) -> Result<Vec<u8>, String>,
    {
        let mut cached = BTreeMap::new();
        let mut unavailable = BTreeMap::new();

        for (report_id, expected) in NATIVE_FEATURE_REPORTS {
            let report = match read(report_id, expected) {
                Ok(report) => report,
                Err(reason) if required_feature(report_id) => {
                    return Err(FeatureError::Required { report_id, reason });
                }
                Err(reason) => {
                    unavailable.insert(report_id, reason);
                    continue;
                }
            };
            if report.len() != expected {
                return Err(FeatureError::WrongLength {
                    report_id,
                    expected,
                    actual: report.len(),
                });
            }
            if report.first() != Some(&report_id) {
                return Err(FeatureError::WrongId {
                    report_id,
                    actual: report.first().copied(),
                });
            }
            cached.insert(report_id, report);
        }

        let pairing = cached
            .get(&feature::PAIRING_INFO)
            .ok_or_else(|| FeatureError::Required {
                report_id: feature::PAIRING_INFO,
                reason: "report was not cached".into(),
            })?;
        let real_mac = feature::read_mac(pairing).ok_or(FeatureError::InvalidMac)?;
        let mut virtual_pairing = pairing.clone();
        feature::derive_virtual_mac(&mut virtual_pairing);
        let virtual_mac = feature::read_mac(&virtual_pairing).ok_or(FeatureError::InvalidMac)?;
        if virtual_mac == real_mac {
            return Err(FeatureError::InvalidMac);
        }
        cached.insert(feature::PAIRING_INFO, virtual_pairing);

        let mut control = HidControlState::default();
        for (report_id, report) in &cached {
            control
                .insert_feature(*report_id, report)
                .map_err(|error| FeatureError::Cache {
                    report_id: *report_id,
                    reason: error.to_string(),
                })?;
        }

        Ok(Self {
            control,
            cached,
            unavailable,
            real_mac,
            virtual_mac,
        })
    }

    pub fn control_state(&self) -> &HidControlState {
        &self.control
    }

    pub fn into_control_state(self) -> HidControlState {
        self.control
    }

    pub fn feature(&self, report_id: u8) -> Option<&[u8]> {
        self.cached.get(&report_id).map(Vec::as_slice)
    }

    pub fn unavailable(&self) -> &BTreeMap<u8, String> {
        &self.unavailable
    }

    pub fn real_mac(&self) -> &str {
        &self.real_mac
    }

    pub fn virtual_mac(&self) -> &str {
        &self.virtual_mac
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn feature_report(id: u8, length: usize) -> Vec<u8> {
        let mut report = vec![0u8; length];
        report[0] = id;
        if id == feature::PAIRING_INFO {
            report[1..7].copy_from_slice(&[0x55, 0x44, 0x33, 0x22, 0x11, 0x00]);
        }
        report
    }

    #[test]
    fn feature_cache_preserves_hardware_data_and_derives_only_the_mac() {
        let features = ControllerFeatures::read_with(|id, length| {
            if id == 0x0a {
                Err("unsupported".into())
            } else {
                Ok(feature_report(id, length))
            }
        })
        .unwrap();

        assert_eq!(features.real_mac(), "00:11:22:33:44:55");
        assert_eq!(features.virtual_mac(), "02:11:22:33:44:55");
        assert_eq!(features.unavailable().get(&0x0a).unwrap(), "unsupported");
        assert!(features.feature(0x0a).is_none());
        assert_eq!(
            features.feature(0x20),
            Some(feature_report(0x20, 64).as_slice())
        );
        assert_eq!(
            features.feature(0x09).unwrap()[1..6],
            [0x55, 0x44, 0x33, 0x22, 0x11]
        );
        assert_eq!(features.feature(0x09).unwrap()[6], 0x02);
    }

    #[test]
    fn a_missing_probe_feature_fails_before_usb_identity_can_open() {
        let error = ControllerFeatures::read_with(|id, length| {
            if id == feature::FIRMWARE_INFO {
                Err("controller stopped answering".into())
            } else {
                Ok(feature_report(id, length))
            }
        })
        .unwrap_err();
        assert_eq!(
            error,
            FeatureError::Required {
                report_id: feature::FIRMWARE_INFO,
                reason: "controller stopped answering".into(),
            }
        );
    }

    #[test]
    fn malformed_optional_features_fail_instead_of_becoming_identity_data() {
        let error = ControllerFeatures::read_with(|id, length| {
            let mut report = feature_report(id, length);
            if id == 0x81 {
                report[0] = 0x80;
            }
            Ok(report)
        })
        .unwrap_err();
        assert_eq!(
            error,
            FeatureError::WrongId {
                report_id: 0x81,
                actual: Some(0x80),
            }
        );
    }

    #[test]
    fn uevent_parser_requires_an_exact_key() {
        let text = "HID_UNIQ_EXTRA=wrong\nHID_UNIQ=00:11:22:33:44:55\n";
        assert_eq!(uevent_value(text, "HID_UNIQ"), Some("00:11:22:33:44:55"));
    }

    #[test]
    fn hooked_discovery_requires_one_unambiguous_hidraw_node() {
        assert!(exactly_one_hidraw(Vec::new()).is_none());
        assert_eq!(
            exactly_one_hidraw(vec!["/dev/hidraw7".into()]),
            Some("/dev/hidraw7".into())
        );
        assert!(exactly_one_hidraw(vec!["/dev/hidraw7".into(), "/dev/hidraw8".into()]).is_none());
    }

    #[test]
    fn discovery_accepts_only_the_private_raw_transport_identity() {
        let temporary = tempfile::tempdir().unwrap();
        let internal = temporary.path().join(format!(
            "{INTERNAL_HID_BUS:04X}:{INTERNAL_HID_VENDOR:04X}:{INTERNAL_HID_PRODUCT:04X}.0001"
        ));
        fs::create_dir_all(internal.join("hidraw/hidraw7")).unwrap();
        fs::write(
            internal.join("uevent"),
            format!(
                "HID_ID={INTERNAL_HID_BUS:04X}:{INTERNAL_HID_VENDOR:08X}:{INTERNAL_HID_PRODUCT:08X}\nHID_UNIQ=00:11:22:33:44:55\n"
            ),
        )
        .unwrap();
        fs::write(
            internal.join("report_descriptor"),
            INTERNAL_HID_REPORT_DESCRIPTOR,
        )
        .unwrap();

        let legacy_sony = temporary.path().join("0003:054C:0CE6.0002");
        fs::create_dir_all(legacy_sony.join("hidraw/hidraw8")).unwrap();
        fs::write(
            legacy_sony.join("uevent"),
            "HID_ID=0003:0000054C:00000CE6\nHID_UNIQ=00:11:22:33:44:55\n",
        )
        .unwrap();
        fs::write(
            legacy_sony.join("report_descriptor"),
            ds5bridge_core::usb::WIRED_REPORT_DESCRIPTOR,
        )
        .unwrap();

        let found = discover_hooked_at(temporary.path());
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].sysfs_path, internal);
        assert_eq!(found[0].hidraw_path, PathBuf::from("/dev/hidraw7"));
        assert_eq!(found[0].address, "00:11:22:33:44:55");
    }

    #[test]
    fn sony_authorization_is_bound_to_both_descriptor_hashes() {
        let token = sony_identity_token();
        assert!(token.contains(BRIDGE_DESCRIPTOR_SHA256));
        assert!(token.contains(NATIVE_HID_REPORT_SHA256));
        assert!(SonyIdentityAuthorization::parse(&token).is_ok());
        assert!(SonyIdentityAuthorization::parse("obsolete-native-v1").is_err());

        let mut changed = token;
        changed.push('0');
        assert!(SonyIdentityAuthorization::parse(&changed).is_err());
    }
}
