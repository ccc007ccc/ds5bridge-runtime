//! Probe: can a userspace process take the DualSense HID connection from BlueZ?
//!
//! The bridge needs to own the controller's L2CAP channels so that no kernel
//! HID device is created for the Bluetooth link.  Otherwise the system ends up
//! with two controllers: the real Bluetooth one and the virtual wired one we
//! intend to publish through `/dev/uhid`.
//!
//! BlueZ's built-in `input` plugin normally claims the HID PSMs.  This probe
//! asks BlueZ for them through `org.bluez.ProfileManager1` and reports what
//! happens, which decides whether the whole approach is viable.
//!
//! It only registers profiles and waits.  It changes no system configuration
//! and unregisters everything on exit.

use std::collections::HashMap;

use anyhow::{Context, Result};
use zbus::zvariant::{ObjectPath, OwnedObjectPath, OwnedValue, Value};
use zbus::{connection, interface, proxy};

/// HumanInterfaceDeviceServiceClass, the UUID BlueZ's input plugin claims.
const HID_UUID: &str = "00001124-0000-1000-8000-00805f9b34fb";
/// Private UUIDs, one per PSM: BlueZ indexes profiles by UUID, so the two raw
/// registrations must not share one.
const RAW_UUID_CONTROL: &str = "6f2d4b10-9c3e-4c6a-9b1f-2c7a5d8e0011";
const RAW_UUID_INTERRUPT: &str = "6f2d4b10-9c3e-4c6a-9b1f-2c7a5d8e0013";

const PSM_HID_CONTROL: u16 = 0x0011;
const PSM_HID_INTERRUPT: u16 = 0x0013;

#[proxy(
    interface = "org.bluez.ProfileManager1",
    default_service = "org.bluez",
    default_path = "/org/bluez"
)]
trait ProfileManager {
    fn register_profile(
        &self,
        profile: &ObjectPath<'_>,
        uuid: &str,
        options: HashMap<&str, &Value<'_>>,
    ) -> zbus::Result<()>;

    fn unregister_profile(&self, profile: &ObjectPath<'_>) -> zbus::Result<()>;
}

struct Profile {
    label: &'static str,
}

#[interface(name = "org.bluez.Profile1")]
impl Profile {
    async fn new_connection(
        &self,
        device: OwnedObjectPath,
        fd: zbus::zvariant::OwnedFd,
        options: HashMap<String, OwnedValue>,
    ) -> zbus::fdo::Result<()> {
        println!(
            "\n*** [{}] NewConnection  device={}  fd={:?}",
            self.label,
            device.as_str(),
            fd
        );
        println!("    options: {:?}", options.keys().collect::<Vec<_>>());
        println!("    => BlueZ handed us the channel; the approach is viable.");
        Ok(())
    }

    async fn request_disconnection(&self, device: OwnedObjectPath) -> zbus::fdo::Result<()> {
        println!(
            "[{}] RequestDisconnection device={}",
            self.label,
            device.as_str()
        );
        Ok(())
    }

    async fn release(&self) {
        println!("[{}] Release", self.label);
    }
}

async fn try_register(
    manager: &ProfileManagerProxy<'_>,
    path: &str,
    uuid: &str,
    options: HashMap<&str, &Value<'_>>,
    what: &str,
) -> bool {
    let object_path = match ObjectPath::try_from(path) {
        Ok(value) => value,
        Err(error) => {
            println!("  {what}: bad object path: {error}");
            return false;
        }
    };
    match manager.register_profile(&object_path, uuid, options).await {
        Ok(()) => {
            println!("  {what}: REGISTERED");
            true
        }
        Err(error) => {
            println!("  {what}: rejected -> {error}");
            false
        }
    }
}

#[tokio::main]
async fn main() -> Result<()> {
    let connection = connection::Builder::system()
        .context("connect to the system bus")?
        .serve_at("/ds5bridge/hid", Profile { label: "hid-uuid" })?
        .serve_at(
            "/ds5bridge/control",
            Profile {
                label: "hid-control",
            },
        )?
        .serve_at(
            "/ds5bridge/interrupt",
            Profile {
                label: "hid-interrupt",
            },
        )?
        .build()
        .await
        .context("publish the Profile1 objects")?;

    let manager = ProfileManagerProxy::new(&connection)
        .await
        .context("reach org.bluez.ProfileManager1")?;

    let role = Value::from("server");
    let auto_connect = Value::from(false);
    let require_auth = Value::from(false);
    let require_authz = Value::from(false);
    let psm_control = Value::from(PSM_HID_CONTROL);
    let psm_interrupt = Value::from(PSM_HID_INTERRUPT);

    println!("== attempt 1: claim the HID UUID that BlueZ's input plugin owns ==");
    let mut options: HashMap<&str, &Value<'_>> = HashMap::new();
    options.insert("Role", &role);
    options.insert("AutoConnect", &auto_connect);
    options.insert("RequireAuthentication", &require_auth);
    options.insert("RequireAuthorization", &require_authz);
    let hid_taken = try_register(&manager, "/ds5bridge/hid", HID_UUID, options, "HID UUID").await;

    println!("\n== attempt 2: ask for the raw HID PSMs under a private UUID ==");
    let mut control_options: HashMap<&str, &Value<'_>> = HashMap::new();
    control_options.insert("Role", &role);
    control_options.insert("PSM", &psm_control);
    control_options.insert("RequireAuthentication", &require_auth);
    control_options.insert("RequireAuthorization", &require_authz);
    let control_ok = try_register(
        &manager,
        "/ds5bridge/control",
        RAW_UUID_CONTROL,
        control_options,
        "PSM 0x11 (control)",
    )
    .await;

    let mut interrupt_options: HashMap<&str, &Value<'_>> = HashMap::new();
    interrupt_options.insert("Role", &role);
    interrupt_options.insert("PSM", &psm_interrupt);
    interrupt_options.insert("RequireAuthentication", &require_auth);
    interrupt_options.insert("RequireAuthorization", &require_authz);
    let interrupt_ok = try_register(
        &manager,
        "/ds5bridge/interrupt",
        RAW_UUID_INTERRUPT,
        interrupt_options,
        "PSM 0x13 (interrupt)",
    )
    .await;

    println!("\n== result ==");
    println!("  HID UUID claimable     : {hid_taken}");
    println!("  raw PSM 0x11 claimable : {control_ok}");
    println!("  raw PSM 0x13 claimable : {interrupt_ok}");

    if hid_taken || control_ok || interrupt_ok {
        println!("\nWaiting for a connection. Press the PS button on the controller.");
        println!("A NewConnection line means BlueZ routed the channel here instead of");
        println!("its input plugin. Silence means the plugin still wins. Ctrl-C to stop.");
        tokio::signal::ctrl_c().await.ok();
    } else {
        println!("\n  Nothing could be claimed while the input plugin is loaded.");
    }

    for path in [
        "/ds5bridge/hid",
        "/ds5bridge/control",
        "/ds5bridge/interrupt",
    ] {
        if let Ok(object_path) = ObjectPath::try_from(path) {
            let _ = manager.unregister_profile(&object_path).await;
        }
    }
    println!("\nunregistered; nothing left behind");
    Ok(())
}
