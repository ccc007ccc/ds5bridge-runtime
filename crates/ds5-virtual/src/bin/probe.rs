//! Create the virtual controller from a real one and report what the kernel does.
//!
//! The unit tests prove the bytes are laid out correctly. They cannot prove the
//! kernel accepts the device and binds `hid-playstation` to it as wired, which
//! is the only thing that matters. An earlier run of this probe is what showed
//! that feature reports are mandatory during probe, so the sequence below reads
//! them from the real controller first.
//!
//! Needs root, for `/dev/uhid` and for the controller's hidraw node.

use std::collections::HashMap;
use std::process::ExitCode;
use std::time::{Duration, Instant};

use ds5_hidraw::HidRaw;
use ds5_virtual::{feature, Incoming, VirtualController};

fn main() -> ExitCode {
    // The access crate already knows how to find a Bluetooth DualSense, so the
    // discovery rule lives in exactly one place.
    let nodes = ds5_access::discover();
    let Some(hidraw_node) = nodes
        .iter()
        .find(|node| node.kind == ds5_access::NodeKind::Hidraw)
    else {
        eprintln!("no Bluetooth DualSense is connected");
        return ExitCode::FAILURE;
    };
    println!("controller: {}", hidraw_node.path.display());

    let mut controller = match HidRaw::open(&hidraw_node.path) {
        Ok(handle) => handle,
        Err(error) => {
            eprintln!("{error}");
            return ExitCode::FAILURE;
        }
    };

    println!("reading the feature reports the driver will ask for");
    let mut features: HashMap<u8, Vec<u8>> = HashMap::new();
    for (id, len) in feature::REQUIRED {
        match controller.feature_report(id, len) {
            Ok(data) => {
                println!(
                    "  0x{id:02X}: {} bytes  {}",
                    data.len(),
                    hex(&data[..8.min(data.len())])
                );
                features.insert(id, data);
            }
            Err(error) => {
                eprintln!("  0x{id:02X}: {error}");
                eprintln!("without this the driver refuses to create the device");
                return ExitCode::FAILURE;
            }
        }
    }

    // The real controller keeps its own registration with hid-playstation, and
    // the driver rejects a second device with an address it has already seen.
    // Deriving an address for the virtual device is what avoids that, and it
    // stays stable so Steam's bindings survive reconnects.
    let real_mac = features
        .get(&feature::PAIRING_INFO)
        .and_then(|data| feature::read_mac(data))
        .unwrap_or_default();
    if let Some(pairing) = features.get_mut(&feature::PAIRING_INFO) {
        feature::derive_virtual_mac(pairing);
    }
    let uniq = features
        .get(&feature::PAIRING_INFO)
        .and_then(|data| feature::read_mac(data))
        .unwrap_or_else(|| "ds5bridge".into());
    println!("real controller: {real_mac}");
    println!("virtual device:  {uniq}");

    let mut virtual_controller = match VirtualController::create(&uniq, features) {
        Ok(handle) => handle,
        Err(error) => {
            eprintln!("{error}");
            return ExitCode::FAILURE;
        }
    };
    println!("created; servicing events");

    // The uhid descriptor has to be serviced continuously, not just until the
    // device starts. The driver reads its feature reports after UHID_OPEN, and
    // an earlier version of this probe stopped reading at that point and let
    // the driver time out. In the bridge proper this is the event loop.
    let deadline = Instant::now() + Duration::from_secs(25);
    let mut report = [0u8; 64];
    report[0] = 0x01;
    report[1..5].fill(0x80);
    let mut sent = false;

    while Instant::now() < deadline {
        match virtual_controller.read_event_within(Duration::from_millis(100)) {
            Ok(Some(Incoming::GetReport { rnum, .. })) => {
                println!("  driver read feature 0x{rnum:02X}, answered");
            }
            Ok(Some(Incoming::Start)) => println!("  UHID_START"),
            Ok(Some(Incoming::Open)) => {
                println!("  UHID_OPEN: a consumer opened it");
                if !sent {
                    if let Err(error) = virtual_controller.send_input(&report) {
                        eprintln!("{error}");
                        return ExitCode::FAILURE;
                    }
                    sent = true;
                    println!("  sent one neutral report");
                }
            }
            Ok(Some(other)) => println!("  {other:?}"),
            Ok(None) => {}
            Err(error) => {
                eprintln!("{error}");
                return ExitCode::FAILURE;
            }
        }
    }

    if !virtual_controller.is_started() {
        eprintln!("the kernel never started the device");
        return ExitCode::FAILURE;
    }
    println!("destroying");
    ExitCode::SUCCESS
}

fn hex(bytes: &[u8]) -> String {
    bytes
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect::<Vec<_>>()
        .join(" ")
}
