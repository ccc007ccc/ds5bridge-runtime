# Downstream Integration

[简体中文](DOWNSTREAM_INTEGRATION.zh-CN.md)

This repository supplies a runtime component, not an installable application.
The downstream product owns the system lifecycle and may be a SteamOS Decky
plugin, a service wrapper, or another supervisor.

## Required Sequence

1. Install the exact kernel modules and persistent system policy for the target
   system. Verify the running kernel before loading anything.
2. Install `libds5bridge_bluez_hook.so` in a stable downstream-owned path.
3. Arrange for the BlueZ process to load the hook and export the same absolute
   `DS5BRIDGE_RUNTIME_DIR` used by the runtime.
4. Restart/reload BlueZ using the product's own lifecycle mechanism. The hook
   cannot be attached retroactively to an already running process.
5. Create a root-owned private runtime directory and a persistent state
   directory. Start the runtime in the foreground:

   ```sh
   ds5bridge-runtime \
     --runtime-dir /run/my-product/ds5bridge \
     --state-dir /var/lib/my-product/ds5bridge \
     --control-uid 1000
   ```

6. Connect the UI/CLI to `control.sock`, check protocol version 19, and render
   `status`/`telemetry` rather than maintaining a second state machine.

The runtime retries a disconnected controller automatically unless it is
explicitly stopped or blocked by an ownership-safe cleanup failure. A
supervisor should stop it with `SIGTERM` and wait for a clean exit before
unloading modules.

## BlueZ Hook

The hook is a separate `cdylib`; it is never linked into the runtime binary.
The process supervisor must provide, in the BlueZ process environment:

```text
LD_PRELOAD=/stable/path/libds5bridge_bluez_hook.so
DS5BRIDGE_RUNTIME_DIR=/run/my-product/ds5bridge
```

The hook rewrites only Sony DualSense `UHID_CREATE2` and related reports, fails
open for every other write, and creates one private microphone datagram per
Bluetooth address. `DS5_HOOK_DEBUG=1` is an optional diagnostic switch; do not
enable it in a normal release.

## Permissions and Policy

The runtime must run as root because it owns ConfigFS, FunctionFS, hidraw ACL
claims and the UDC gate. It never guesses a non-root client. Pass an explicit
`--control-uid` if a UI needs access; the socket remains mode `0600`.

The downstream must install persistent policy for the internal audio card:

```text
SUBSYSTEM=="sound", KERNEL=="card[0-9]*", ATTR{id}=="DS5BridgeInt", \
  ENV{ACP_IGNORE}="1", ENV{PULSE_IGNORE}="1"
```

It must also provide the WirePlumber rule that keeps the desired host routes
while hiding the internal USB ancestry of the convenience route. These files
are product policy and are intentionally absent from this repository.

The runtime itself creates only a volatile, address-scoped udev claim while a
controller is active. That claim is removed during ordered teardown and is
never a replacement for the downstream's persistent policy.

## Updates and Uninstall

Updating the downstream UI does not require changing the runtime's data path.
If the runtime binary or hook changes, the supervisor should:

1. stop the runtime and wait for its socket and owned ConfigFS objects to go
   away;
2. replace the binary/hook atomically;
3. reattach the hook to BlueZ if the process image changed;
4. start the new runtime and verify `status`.

Uninstall is also downstream-owned. It should stop the runtime, remove only
modules and persistent files it can prove it owns, and leave unrelated
Bluetooth/audio configuration untouched. The runtime has no self-uninstall
command.

## Platform Scope

SteamOS is the first downstream target. Its immutable host means the product
should keep toolchains, headers and module artifacts in its own managed layer;
the runtime itself remains distribution-neutral. Other Linux products can use
the same contracts while supplying their own module and service integration.
