# Module: virtual-device

Own `/dev/uhid`, publish a controller that the system treats as a wired
DualSense, and pump translated reports into it.

Status: implemented as `crates/ds5-virtual`, verified on hardware.

## Why uhid rather than anything else

`hid-playstation` decides how to drive a DualSense by looking at `hdev->bus`.
A uhid device declares its own bus, so creating one with `BUS_USB`, vendor
`0x054C` and product `0x0CE6` makes the kernel bind it as a wired controller and
apply the wired protocol. Games then see the wired report format through the
same path they would for a cabled controller.

This is not a trick played on the kernel: uhid exists so userspace can publish
HID devices, and BlueZ already uses it for every Bluetooth HID device on the
system, including the controller this bridge takes over. The device that appears
under `/sys/devices/virtual/misc/uhid/0005:054C:0CE6.*` is itself a uhid device.

## Interface

```rust
pub struct VirtualController { /* owns the uhid fd */ }

impl VirtualController {
    pub fn create(uniq: &str, features: HashMap<u8, Vec<u8>>) -> Result<Self>;
    pub fn send_input(&mut self, report: &[u8]) -> Result<()>;
    pub fn read_event_within(&mut self, timeout: Duration) -> Result<Option<Incoming>>;
    pub fn destroy(self) -> Result<()>;
}
```

`create` takes the feature cache rather than a report descriptor, and that is
load-bearing rather than incidental: the descriptor is a constant
(`WIRED_REPORT_DESCRIPTOR`), while the feature reports **must** already be
present when the device is created, or `hid-playstation` logs "Failed to
create dualsense" and the probe fails. See *Feature reports* below. A
constructor that took only a descriptor could not enforce that ordering.

`Drop` sends `UHID_DESTROY`, so a panic cannot leave an orphan device behind for
the user to find in their controller list.

## Report descriptor

The descriptor must be the wired one, not the Bluetooth one, or the kernel will
expect `0x31`. A physical DualSense exposes a 289-byte descriptor over USB. It
ends after feature report `0xF5`; the 321-byte Bluetooth descriptor continues
with feature reports `0xF6` through `0xF9`.

`WIRED_REPORT_DESCRIPTOR` is the USB descriptor captured directly from the
controller. Reusing those bytes rather than changing only the advertised bus
means the virtual device declares the same HID capabilities as native USB.

The BlueZ hook also converts feature reports at the UHID boundary. A reply is
converted only when its report id is declared by the native USB descriptor,
its length exactly matches that declaration, and its final four bytes pass the
Bluetooth `0xA3` CRC check. The hook then replaces only that CRC with the four
zero bytes returned by native USB. Calibration, MAC, hardware, firmware,
capability and all other controller-specific fields come live from the
connected controller. This keeps different controller revisions distinct
instead of publishing one captured sample for every device.

## Output from the host

The host writes output reports to the virtual device: rumble, LED colour,
trigger effects. `read_event_within` surfaces them as `Incoming::Output` so the
bridge can translate them into Bluetooth output reports and forward them to the
real controller; `GetReport` requests are answered from the feature cache
inside the same call, because the driver blocks on them during probe.

This is the reverse direction of the hot path and shares its rule: no allocation
per event, no logging.

## Identity

Steam identifies controllers partly by the strings the device reports. The
virtual device should present the same manufacturer, product and serial the
firmware used, so a game or a Steam configuration that already recognises a
DualSense continues to.

For the BlueZ hook, `UHID_CREATE2` publishes the native Sony name, `BUS_USB`,
VID/PID, HID 1.11 version, country 0 and the exact 289-byte USB report
descriptor. `hid-playstation` then exposes input version `0x8111`, matching a
native USB DualSense. UHID cannot create a USB parent or a real port path, so
the hook deliberately does not invent USB sysfs ancestry, `ID_PATH` or audio
interfaces.

This was posed here as an open question — reuse the firmware's serial verbatim,
or derive one from the controller's Bluetooth address? — but it is not open,
and *The address has to be the virtual device's own* below settles it. The
driver refuses to probe a second device with a MAC it already knows, so the
address must be derived. A fixed serial would make two bridged controllers
collide as well as indistinguishable.

## Failure behaviour

| Failure | Behaviour |
|---|---|
| `/dev/uhid` not accessible | the bridge cannot run; report clearly that root is required rather than failing obscurely |
| create fails | release the claim before exiting, so the real controller comes back |
| write fails mid-session | count it and carry on; the next report is 1.5 ms away and is a fresh full state |
| process dies | `Drop` destroys the device; if it does not run, the kernel removes it when the fd closes |

The last row matters: a uhid device is bound to its file descriptor, so the
kernel cleans up even after a hard kill. That is a property worth relying on,
and it is why the virtual device is safer to own than the udev rule.

## Performance

`send_input` is on the hot path. It writes a `uhid_event` with the report
inline; the event struct is preallocated and reused, so the call is one `write`
syscall and no allocation.

The measured cost of that syscall, and the interval between successive input
reports, are what the telemetry module reports as bridge latency and poll rate.

## Feature reports are mandatory, not optional

Measured, not assumed. Creating the device with no `UHID_GET_REPORT` handling
gets this far and no further:

```
playstation 0003:054C:0CE6.001D: hidraw6: USB HID v1.00 Gamepad
playstation 0003:054C:0CE6.001D: Failed to retrieve feature with reportID 9: -5
playstation 0003:054C:0CE6.001D: Failed to retrieve DualSense pairing info: -5
playstation 0003:054C:0CE6.001D: Failed to get MAC address from DualSense
playstation 0003:054C:0CE6.001D: Failed to create dualsense.
```

The first line is the result that matters: `0003` is `BUS_USB`, so declaring the
bus does make the driver use the wired protocol. The rest is the driver
refusing to finish because it cannot read report `0x09`.

`hid-playstation` reads feature reports during probe and gives up if they do not
answer. The three the firmware caches are exactly the ones needed:

| Report | Length | Purpose |
|---|---|---|
| `0x09` | 20 | pairing info, which is where the driver gets the MAC address |
| `0x20` | 64 | firmware version |
| `0x05` | 41 | calibration for the motion sensors |

Two consequences:

* The virtual device **must** answer `UHID_GET_REPORT` synchronously, replying
  with `UHID_GET_REPORT_REPLY` carrying the real controller's data.
* Those replies can only come from the real controller, so the bridge reads and
  caches all three over hidraw **before** creating the virtual device. This is
  why the firmware has `request_host_probe_features` and waits for it; that code
  was not incidental.

This also answers the ordering question: the device is created after the cache
is populated, never before.

## The address has to be the virtual device's own

Also measured. With the feature reports answered, the driver got further and
then refused for a different reason:

```
Duplicate device found for MAC address a0:fa:9c:35:29:6f.
probe with driver playstation failed with error -17
```

`hid-playstation` keys its devices by MAC. The real controller keeps its own
registration — the access module hides its nodes from unprivileged programs but
does not unregister it — so the virtual device needs an address of its own.

Unbinding the real device from the driver was tried and rejected: it destroys
the hidraw node the bridge reads the controller through, and nothing else binds
in its place. Deriving an address is what works.

*Flipping* the locally-administered bit — XOR, not OR — is what the code does,
and the distinction is the whole point. OR would leave the address unchanged
whenever that bit happened to already be set, producing the duplicate-MAC
failure above for exactly the controllers hardest to debug. XOR always yields a
different address. It is also deterministic, so Steam's per-controller bindings
survive reconnects, and self-evidently not manufacturer-assigned.

## Verified result

With the feature cache populated and a derived address:

```
playstation 0003:054C:0CE6.0020: hidraw7: USB HID v1.00 Gamepad on ds5bridge/a2:fa:9c:35:29:6f
input: DualSense Wireless Controller
input: DualSense Wireless Controller Motion Sensors
input: DualSense Wireless Controller Touchpad
input: DualSense Wireless Controller Headset Jack
playstation: Registered DualSense controller hw_version=0x00000810 fw_version=0x0110002a
```

Three things in that output settle the design:

* `0003` is `BUS_USB`, so the driver used the wired protocol.
* `Headset Jack` exists only on the wired path; the Bluetooth device does not
  publish it. Its presence is proof the wired protocol is really in use rather
  than merely requested.
* `hw_version` and `fw_version` match the real controller, because the feature
  reports were forwarded rather than fabricated.

The driver then began sending output reports with id `0x02`, which is the wired
output format, confirming the reverse direction is wired too.

## Open questions

* Whether the driver ever re-reads these reports after probe, which would mean
  the cache has to stay valid rather than only being needed once. Observed
  behaviour so far: `0x05` was read twice, so the cache must stay available for
  the lifetime of the device.
