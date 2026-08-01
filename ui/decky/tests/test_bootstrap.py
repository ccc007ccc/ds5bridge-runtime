from __future__ import annotations

import fcntl
import hashlib
import json
import os
import shutil
import socket
import subprocess
import sys
import tempfile
import unittest
from collections.abc import Callable
from pathlib import Path
from unittest.mock import patch


DECKY_ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(DECKY_ROOT / "py_modules"))

from ds5bridge_backend import bootstrap  # noqa: E402


def elf64(machine: int, tag: bytes) -> bytes:
    contents = bytearray(128)
    contents[:4] = b"\x7fELF"
    contents[4] = 2
    contents[5] = 1
    contents[6] = 1
    contents[16:18] = (3).to_bytes(2, "little")
    contents[18:20] = machine.to_bytes(2, "little")
    contents[64 : 64 + len(tag)] = tag
    return bytes(contents)


def write_file(path: Path, contents: bytes, mode: int) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_bytes(contents)
    path.chmod(mode)


def build_package(root: Path, version: str, tag: bytes = b"one") -> str:
    payload = root / "payload"
    if payload.exists():
        shutil.rmtree(payload)
    payload.mkdir(parents=True)
    payload.chmod(0o755)

    contents = {
        "bin/ds5bridged": elf64(62, b"daemon-" + tag),
        "lib/libds5_uhid_hook.so": elf64(62, b"hook-" + tag),
        "systemd/ds5bridge.service": (
            bootstrap.MANAGED_MARKER
            + b"[Service]\nExecStart=/var/lib/ds5bridge/current/bin/ds5bridged\n"
            + b"# "
            + tag
            + b"\n"
        ),
        "systemd/bluetooth.service.d/50-ds5bridge-hook.conf": (
            bootstrap.MANAGED_MARKER
            + b"[Service]\nEnvironment=LD_PRELOAD=/var/lib/ds5bridge/current/lib/libds5_uhid_hook.so\n"
        ),
        "wireplumber/90-ds5bridge-usb-audio.conf": (
            bootstrap.MANAGED_MARKER + b"monitor.alsa.rules = []\n# " + tag + b"\n"
        ),
    }

    entries: list[bootstrap.ManifestFile] = []
    for relative in sorted(contents):
        spec = bootstrap.EXPECTED_FILES[relative]
        path = payload / relative
        write_file(path, contents[relative], bootstrap.PACKAGE_FILE_MODE)
        entries.append(
            bootstrap.ManifestFile(
                relative,
                len(contents[relative]),
                hashlib.sha256(contents[relative]).hexdigest(),
                spec.mode,
            )
        )
    for directory in payload.rglob("*"):
        if directory.is_dir():
            directory.chmod(0o755)

    files = tuple(entries)
    release_id = bootstrap._release_id(version, "x86_64", files)
    manifest = {
        "schema": bootstrap.MANIFEST_SCHEMA,
        "product": bootstrap.PRODUCT,
        "version": version,
        "architecture": "x86_64",
        "release_id": release_id,
        "files": [
            {
                "path": entry.path,
                "size": entry.size,
                "sha256": entry.sha256,
                "mode": f"{entry.mode:04o}",
            }
            for entry in files
        ],
    }
    write_file(
        payload / "manifest.json",
        (json.dumps(manifest, indent=2, sort_keys=True) + "\n").encode(),
        bootstrap.PACKAGE_FILE_MODE,
    )
    root.chmod(0o755)
    return release_id


class Runner:
    def __init__(
        self,
        fail_calls: set[int] | None = None,
        *,
        fail_stop: bool = False,
        fail_start: bool = False,
        fail_wireplumber: bool = False,
        fail_bluetooth_calls: set[int] | None = None,
        on_stop: Callable[[], None] | None = None,
        daemon_running: bool = False,
    ) -> None:
        self.calls = 0
        self.stop_calls = 0
        self.start_calls = 0
        self.wireplumber_calls = 0
        self.bluetooth_calls = 0
        self.events: list[str] = []
        self.fail_calls = fail_calls or set()
        self.fail_stop = fail_stop
        self.fail_start = fail_start
        self.fail_wireplumber = fail_wireplumber
        self.fail_bluetooth_calls = fail_bluetooth_calls or set()
        self.on_stop = on_stop
        self._daemon_running = daemon_running
        self.bluetooth_invocation = "1" * 32
        self.wireplumber_invocation = "2" * 32

    def daemon_reload(self) -> None:
        self.calls += 1
        self.events.append("daemon-reload")
        if self.calls in self.fail_calls:
            raise bootstrap.BootstrapError("injected daemon-reload failure")

    def stop_daemon(self) -> None:
        self.stop_calls += 1
        self.events.append("stop-daemon")
        if self.fail_stop:
            raise bootstrap.BootstrapError("injected daemon stop failure")
        self._daemon_running = False
        if self.on_stop is not None:
            self.on_stop()

    def start_daemon(self) -> None:
        self.start_calls += 1
        self.events.append("start-daemon")
        if self.fail_start:
            raise bootstrap.BootstrapError("injected daemon start failure")
        self._daemon_running = True

    def daemon_running(self, _socket_path: Path) -> bool:
        return self._daemon_running

    def service_instances(self, _desktop_uid: int) -> bootstrap.ServiceInstances:
        return bootstrap.ServiceInstances(
            bluetooth=self.bluetooth_invocation,
            wireplumber=self.wireplumber_invocation,
        )

    def restart_wireplumber(self, _desktop_uid: int) -> None:
        self.wireplumber_calls += 1
        self.events.append("restart-wireplumber")
        if self.fail_wireplumber:
            raise bootstrap.BootstrapError("injected WirePlumber restart failure")
        self.wireplumber_invocation = f"{self.wireplumber_calls + 2:032x}"

    def restart_bluetooth(self) -> None:
        self.bluetooth_calls += 1
        self.events.append("restart-bluetooth")
        if self.bluetooth_calls in self.fail_bluetooth_calls:
            raise bootstrap.BootstrapError("injected Bluetooth restart failure")
        self.bluetooth_invocation = f"{self.bluetooth_calls + 4:032x}"


class Fixture:
    def __init__(self) -> None:
        self.temporary = tempfile.TemporaryDirectory()
        self.root = Path(self.temporary.name)
        self.package = self.root / "package"
        self.package.mkdir(mode=0o755)
        self.state_parent = self.root / "var/lib"
        self.scratch_parent = self.root / "var/tmp"
        self.systemd = self.root / "etc/systemd/system"
        self.xdg = self.root / "etc/xdg"
        self.runtime_socket = self.root / "run/ds5bridge/control.sock"
        self.module_root = self.root / "sys/module"
        self.project_udc = self.root / "sys/class/udc/ds5bridge-vhci-udc.0"
        self.project_uac_state = self.root / "sys/class/misc/ds5bridge-uac-state"
        self.project_uac_device = self.root / "dev/ds5bridge-uac-state"
        self.project_gadget = (
            self.root / "sys/kernel/config/usb_gadget/ds5bridge_native"
        )
        self.project_host = (
            self.root / "sys/devices/platform/ds5bridge-vhci-hcd.0"
        )
        self.internal_audio_rule = (
            self.root / "run/udev/rules.d/61-ds5bridge-internal-audio.rules"
        )
        self.boot_id = self.root / "proc/sys/kernel/random/boot_id"
        for directory in (
            self.state_parent,
            self.scratch_parent,
            self.systemd,
            self.xdg,
            self.runtime_socket.parents[1],
        ):
            directory.mkdir(parents=True, mode=0o755)
            directory.chmod(0o755)
        write_file(
            self.boot_id,
            b"00000000-0000-4000-8000-000000000001\n",
            0o444,
        )
        self.layout = bootstrap.Layout(
            self.package,
            state_parent=self.state_parent,
            scratch_parent=self.scratch_parent,
            systemd_root=self.systemd,
            xdg_root=self.xdg,
            runtime_socket=self.runtime_socket,
            module_root=self.module_root,
            project_udc=self.project_udc,
            project_uac_state=self.project_uac_state,
            project_uac_device=self.project_uac_device,
            project_gadget=self.project_gadget,
            project_host=self.project_host,
            internal_audio_rule=self.internal_audio_rule,
            boot_id_path=self.boot_id,
            desktop_uid=1000,
        )

    def close(self) -> None:
        self.temporary.cleanup()

    def mark_modules_ready(self) -> None:
        for path in (
            self.module_root / "ds5bridge_gadget",
            self.module_root / "ds5bridge_vhci",
            self.project_udc,
            self.project_uac_state,
        ):
            path.mkdir(parents=True, exist_ok=True)
        write_file(self.project_uac_device, b"ready\n", 0o600)
        state_directory = self.layout.state_root / "kernel/state"
        state_directory.mkdir(parents=True, mode=0o700)
        state_directory.chmod(0o700)
        state = {
            "schema": 5,
            "accepted_index": None,
            "selected_candidate": None,
            "last_known_good": {
                "boot_id": "00000000-0000-4000-8000-000000000001",
                "kernel_release": os.uname().release,
                "manifest_sha256": "a" * 64,
            },
            "pending_attempt": None,
            "loaded_attempt": {
                "boot_id": "00000000-0000-4000-8000-000000000001",
                "kernel_release": os.uname().release,
                "manifest_sha256": "a" * 64,
            },
            "quarantine": {},
        }
        write_file(
            state_directory / "state.json",
            (json.dumps(state, indent=2, sort_keys=True) + "\n").encode(),
            0o600,
        )

    def manager(self, runner: Runner | None = None, owner: int | None = None) -> bootstrap.Bootstrap:
        return bootstrap.Bootstrap(
            self.layout,
            expected_owner=os.geteuid() if owner is None else owner,
            architecture="x86_64",
            runner=runner or Runner(),
            require_root=False,
        )


class BootstrapTests(unittest.TestCase):
    def setUp(self) -> None:
        self.fixture = Fixture()

    def tearDown(self) -> None:
        self.fixture.close()

    def test_fresh_install_is_versioned_enabled_and_starts_only_the_daemon(self) -> None:
        release_id = build_package(self.fixture.package, "0.1.0")
        runner = Runner()
        manager = self.fixture.manager(runner)

        self.assertFalse(manager.status()["installed"])
        result = manager.install()

        self.assertTrue(result["installed"])
        self.assertTrue(result["changed"])
        self.assertTrue(result["integration_activation_required"])
        self.assertFalse(result["integration_active"])
        self.assertTrue(result["daemon_running"])
        self.assertFalse(result["daemon_start_required"])
        self.assertEqual(runner.calls, 1)
        self.assertEqual(runner.start_calls, 1)
        self.assertEqual(runner.bluetooth_calls, 0)
        self.assertEqual(runner.wireplumber_calls, 0)
        self.assertEqual(
            os.readlink(self.fixture.layout.current), f"versions/{release_id}"
        )
        self.assertEqual(
            os.readlink(self.fixture.layout.service_wants_link),
            "../ds5bridge.service",
        )
        self.assertTrue(self.fixture.layout.integration_activation.is_file())
        self.assertTrue(self.fixture.layout.integration_readiness.is_file())
        self.assertFalse(
            json.loads(self.fixture.layout.integration_readiness.read_text())["ready"]
        )
        installed = self.fixture.layout.versions_root / release_id
        self.assertTrue((installed / "bin/ds5bridged").is_file())
        for relative, spec in bootstrap.EXPECTED_FILES.items():
            self.assertEqual(
                (installed / relative).stat().st_mode & 0o777,
                spec.mode,
                relative,
            )
        self.assertEqual(
            (installed / "manifest.json").stat().st_mode & 0o777,
            0o644,
        )
        self.assertEqual(
            (self.fixture.layout.service).read_bytes(),
            (installed / "systemd/ds5bridge.service").read_bytes(),
        )

    def test_reinstalling_the_same_release_is_idempotent(self) -> None:
        build_package(self.fixture.package, "0.1.0")
        runner = Runner()
        manager = self.fixture.manager(runner)
        manager.install()

        result = manager.install()

        self.assertFalse(result["changed"])
        self.assertEqual(runner.calls, 2)
        self.assertEqual(runner.start_calls, 1)

    def test_bootstrap_refuses_to_interrupt_a_daemon_lifecycle_operation(self) -> None:
        build_package(self.fixture.package, "0.1.0")
        runner = Runner()
        manager = self.fixture.manager(runner)
        manager.install()
        lock_path = self.fixture.layout.state_root / ".bootstrap.lock"
        descriptor = os.open(lock_path, os.O_RDWR | os.O_CLOEXEC | os.O_NOFOLLOW)
        try:
            fcntl.flock(descriptor, fcntl.LOCK_EX | fcntl.LOCK_NB)
            with self.assertRaisesRegex(
                bootstrap.BootstrapError, "lifecycle or bootstrap"
            ):
                manager.install()
        finally:
            fcntl.flock(descriptor, fcntl.LOCK_UN)
            os.close(descriptor)

        self.assertEqual(runner.calls, 1)
        self.assertEqual(runner.stop_calls, 0)

    def test_repairing_published_integration_stops_the_daemon_and_requires_setup_again(self) -> None:
        build_package(self.fixture.package, "0.1.0")
        runner = Runner()
        manager = self.fixture.manager(runner)
        manager.install()
        self.fixture.layout.wireplumber_rule.unlink()

        result = manager.install()

        self.assertTrue(result["changed"])
        self.assertEqual(runner.stop_calls, 1)
        self.assertEqual(runner.start_calls, 2)
        self.assertTrue(result["integration_activation_required"])
        self.assertFalse(
            json.loads(self.fixture.layout.integration_readiness.read_text())["ready"]
        )

    def test_payload_rejects_links_extra_files_modes_and_owner(self) -> None:
        mutations = ("link", "hardlink", "extra", "mode", "owner")
        for mutation in mutations:
            with self.subTest(mutation=mutation):
                self.fixture.close()
                self.fixture = Fixture()
                build_package(self.fixture.package, "0.1.0")
                owner = None
                if mutation == "link":
                    path = self.fixture.package / "payload/lib/libds5_uhid_hook.so"
                    path.unlink()
                    path.symlink_to("../bin/ds5bridged")
                elif mutation == "hardlink":
                    os.link(
                        self.fixture.package / "payload/bin/ds5bridged",
                        self.fixture.package / "hardlink",
                    )
                elif mutation == "extra":
                    write_file(self.fixture.package / "payload/extra", b"no", 0o644)
                elif mutation == "mode":
                    (self.fixture.package / "payload/bin/ds5bridged").chmod(0o775)
                else:
                    owner = os.geteuid() + 1

                with self.assertRaises(bootstrap.BootstrapError):
                    self.fixture.manager(owner=owner).status()

    def test_payload_requires_decky_loader_normalized_modes(self) -> None:
        build_package(self.fixture.package, "0.1.0")
        (self.fixture.package / "payload/systemd/ds5bridge.service").chmod(0o644)

        with self.assertRaisesRegex(bootstrap.BootstrapError, "unsafe metadata"):
            self.fixture.manager().status()

    def test_boolean_manifest_schema_is_rejected(self) -> None:
        build_package(self.fixture.package, "0.1.0")
        path = self.fixture.package / "payload/manifest.json"
        manifest = json.loads(path.read_text())
        manifest["schema"] = True
        write_file(
            path,
            (json.dumps(manifest, indent=2, sort_keys=True) + "\n").encode(),
            bootstrap.PACKAGE_FILE_MODE,
        )

        with self.assertRaisesRegex(bootstrap.BootstrapError, "schema or product"):
            self.fixture.manager().status()

    def test_foreign_system_file_is_never_replaced(self) -> None:
        build_package(self.fixture.package, "0.1.0")
        self.fixture.layout.service.write_text("foreign\n")
        self.fixture.layout.service.chmod(0o644)

        with self.assertRaisesRegex(bootstrap.BootstrapError, "foreign file"):
            self.fixture.manager().install()

        self.assertEqual(self.fixture.layout.service.read_text(), "foreign\n")
        self.assertFalse(self.fixture.layout.current.exists())

    def test_another_bluetooth_preload_blocks_installation(self) -> None:
        build_package(self.fixture.package, "0.1.0")
        dropins = self.fixture.layout.bluetooth_dropin_dir
        dropins.mkdir(mode=0o755)
        write_file(
            dropins / "10-foreign.conf",
            b"[Service]\nEnvironment=LD_PRELOAD=/foreign.so\n",
            0o644,
        )

        with self.assertRaisesRegex(bootstrap.BootstrapError, "another Bluetooth"):
            self.fixture.manager().install()

        self.assertFalse(self.fixture.layout.current.exists())

    def test_unsafe_foreign_bluetooth_dropin_blocks_installation(self) -> None:
        build_package(self.fixture.package, "0.1.0")
        dropins = self.fixture.layout.bluetooth_dropin_dir
        dropins.mkdir(mode=0o755)
        write_file(dropins / "10-foreign.conf", b"[Service]\n", 0o666)

        with self.assertRaisesRegex(bootstrap.BootstrapError, "cannot prove"):
            self.fixture.manager().install()

        self.assertFalse(self.fixture.layout.current.exists())

    def test_failed_update_restores_current_and_every_stable_file(self) -> None:
        first_release = build_package(self.fixture.package, "0.1.0", b"one")
        self.fixture.manager().install()
        old_service = self.fixture.layout.service.read_bytes()
        old_rule = self.fixture.layout.wireplumber_rule.read_bytes()

        second_release = build_package(self.fixture.package, "0.2.0", b"two")
        runner = Runner({1}, daemon_running=True)
        manager = self.fixture.manager(runner)
        with self.assertRaisesRegex(bootstrap.BootstrapError, "injected"):
            manager.install()

        self.assertEqual(runner.calls, 2)
        self.assertEqual(runner.stop_calls, 1)
        self.assertEqual(runner.start_calls, 1)
        self.assertEqual(
            os.readlink(self.fixture.layout.current), f"versions/{first_release}"
        )
        self.assertEqual(self.fixture.layout.service.read_bytes(), old_service)
        self.assertEqual(self.fixture.layout.wireplumber_rule.read_bytes(), old_rule)
        self.assertTrue((self.fixture.layout.versions_root / second_release).is_dir())
        status = manager.status()
        self.assertTrue(status["installed"])
        self.assertTrue(status["update_available"])

    def test_failed_fresh_install_leaves_no_active_system_entry(self) -> None:
        release = build_package(self.fixture.package, "0.1.0")
        runner = Runner({1})

        with self.assertRaisesRegex(bootstrap.BootstrapError, "injected"):
            self.fixture.manager(runner).install()

        self.assertEqual(runner.calls, 2)
        for path in (
            self.fixture.layout.current,
            self.fixture.layout.service,
            self.fixture.layout.bluetooth_dropin,
            self.fixture.layout.wireplumber_rule,
            self.fixture.layout.service_wants_link,
        ):
            self.assertFalse(path.exists(), str(path))
        self.assertTrue((self.fixture.layout.versions_root / release).is_dir())

    def test_running_daemon_is_safely_restarted_for_a_release_switch(self) -> None:
        first = build_package(self.fixture.package, "0.1.0", b"one")
        runner = Runner()
        manager = self.fixture.manager(runner)
        manager.install()
        second = build_package(self.fixture.package, "0.2.0", b"two")
        result = manager.install()

        self.assertTrue(result["changed"])
        self.assertEqual(result["previous_release"], first)
        self.assertEqual(runner.stop_calls, 1)
        self.assertEqual(runner.start_calls, 2)
        self.assertEqual(runner.bluetooth_calls, 0)
        self.assertEqual(
            os.readlink(self.fixture.layout.current), f"versions/{second}"
        )

    def test_a_stale_socket_name_is_not_reported_as_a_running_daemon(self) -> None:
        self.fixture.runtime_socket.parent.mkdir(parents=True)
        endpoint = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        endpoint.bind(str(self.fixture.runtime_socket))
        endpoint.close()

        self.assertTrue(bootstrap._socket_exists(self.fixture.runtime_socket))
        self.assertFalse(bootstrap._daemon_accepting(self.fixture.runtime_socket))

    def test_complete_setup_refreshes_audio_then_bluetooth_after_modules_load(self) -> None:
        build_package(self.fixture.package, "0.1.0")
        runner = Runner()
        manager = self.fixture.manager(runner)
        manager.install()
        self.fixture.mark_modules_ready()

        result = manager.complete_setup()

        self.assertTrue(result["installed"])
        self.assertTrue(result["setup_completed"])
        self.assertTrue(result["integration_active"])
        self.assertFalse(result["integration_activation_required"])
        self.assertTrue(
            json.loads(self.fixture.layout.integration_readiness.read_text())["ready"]
        )
        self.assertEqual(runner.calls, 1)
        self.assertEqual(runner.wireplumber_calls, 1)
        self.assertEqual(runner.bluetooth_calls, 1)
        self.assertEqual(
            runner.events[-2:], ["restart-wireplumber", "restart-bluetooth"]
        )

    def test_both_service_instances_must_change_before_setup_is_active(self) -> None:
        build_package(self.fixture.package, "0.1.0")
        runner = Runner()
        manager = self.fixture.manager(runner)
        manager.install()

        runner.restart_bluetooth()
        status = manager.status()
        self.assertFalse(status["integration_active"])

        runner.restart_wireplumber(1000)
        status = manager.status()
        self.assertFalse(status["integration_active"])

        self.fixture.mark_modules_ready()
        result = manager.complete_setup()
        self.assertTrue(result["integration_active"])
        self.assertEqual(runner.bluetooth_calls, 1)
        self.assertEqual(runner.wireplumber_calls, 1)

    def test_a_new_boot_activates_both_published_integrations(self) -> None:
        build_package(self.fixture.package, "0.1.0")
        runner = Runner()
        manager = self.fixture.manager(runner)
        manager.install()
        self.fixture.boot_id.chmod(0o644)
        write_file(
            self.fixture.boot_id,
            b"00000000-0000-4000-8000-000000000002\n",
            0o444,
        )

        status = manager.status()

        self.assertTrue(status["integration_active"])
        self.assertFalse(status["integration_activation_required"])

    def test_userspace_update_requires_new_service_instances_again(self) -> None:
        build_package(self.fixture.package, "0.1.0", b"one")
        runner = Runner()
        manager = self.fixture.manager(runner)
        manager.install()
        self.fixture.mark_modules_ready()
        manager.complete_setup()
        self.assertTrue(manager.status()["integration_active"])

        build_package(self.fixture.package, "0.2.0", b"two")
        result = manager.install()

        self.assertFalse(result["integration_active"])
        self.assertTrue(result["integration_activation_required"])
        self.assertFalse(
            json.loads(self.fixture.layout.integration_readiness.read_text())["ready"]
        )
        self.assertEqual(runner.wireplumber_calls, 1)
        self.assertEqual(runner.bluetooth_calls, 1)

    def test_daemon_recovery_does_not_touch_bluetooth_or_audio(self) -> None:
        build_package(self.fixture.package, "0.1.0")
        runner = Runner()
        manager = self.fixture.manager(runner)
        manager.install()
        runner.stop_daemon()

        result = manager.start()

        self.assertTrue(result["daemon_running"])
        self.assertFalse(result["daemon_start_required"])
        self.assertEqual(runner.start_calls, 2)
        self.assertEqual(runner.bluetooth_calls, 0)
        self.assertEqual(runner.wireplumber_calls, 0)

    def test_production_systemctl_verbs_have_no_caller_selected_target(self) -> None:
        runner = object.__new__(bootstrap.SystemctlRunner)
        runner.systemctl = Path("/usr/bin/systemctl")
        with patch.object(bootstrap.subprocess, "run") as execute:
            execute.return_value.returncode = 0
            execute.return_value.stderr = b""
            execute.return_value.stdout = b""
            runner.stop_daemon()
            runner.start_daemon()
            runner.restart_wireplumber(1000)
            runner.restart_bluetooth()

        self.assertEqual(
            [call.args[0] for call in execute.call_args_list],
            [
                ["/usr/bin/systemctl", "stop", "ds5bridge.service"],
                ["/usr/bin/systemctl", "start", "ds5bridge.service"],
                [
                    "/usr/bin/systemctl",
                    "--machine=1000@.host",
                    "--user",
                    "restart",
                    "wireplumber.service",
                ],
                ["/usr/bin/systemctl", "restart", "bluetooth.service"],
            ],
        )
        for call in execute.call_args_list:
            self.assertNotIn("shell", call.kwargs)

    def test_production_service_instance_probe_uses_fixed_system_and_user_units(self) -> None:
        runner = object.__new__(bootstrap.SystemctlRunner)
        runner.systemctl = Path("/usr/bin/systemctl")
        responses = [
            subprocess.CompletedProcess(
                [],
                0,
                stdout=b"InvocationID=1f" + b"0" * 30 + b"\nActiveState=active\n",
                stderr=b"",
            ),
            subprocess.CompletedProcess(
                [],
                0,
                stdout=b"ActiveState=active\nInvocationID=2f" + b"0" * 30 + b"\n",
                stderr=b"",
            ),
        ]
        with patch.object(bootstrap.subprocess, "run", side_effect=responses) as execute:
            instances = runner.service_instances(1000)

        self.assertEqual(instances.bluetooth, "1f" + "0" * 30)
        self.assertEqual(instances.wireplumber, "2f" + "0" * 30)
        self.assertEqual(
            [call.args[0] for call in execute.call_args_list],
            [
                [
                    "/usr/bin/systemctl",
                    "show",
                    "--property=ActiveState",
                    "--property=InvocationID",
                    "bluetooth.service",
                ],
                [
                    "/usr/bin/systemctl",
                    "--machine=1000@.host",
                    "--user",
                    "show",
                    "--property=ActiveState",
                    "--property=InvocationID",
                    "wireplumber.service",
                ],
            ],
        )

    def test_setup_refuses_an_incomplete_installation(self) -> None:
        build_package(self.fixture.package, "0.1.0")

        with self.assertRaisesRegex(bootstrap.BootstrapError, "not installed"):
            self.fixture.manager().complete_setup()

    def test_setup_refuses_to_restart_services_before_modules_are_loaded(self) -> None:
        build_package(self.fixture.package, "0.1.0")
        runner = Runner()
        manager = self.fixture.manager(runner)
        manager.install()

        with self.assertRaisesRegex(bootstrap.BootstrapError, "load the verified"):
            manager.complete_setup()

        self.assertEqual(runner.bluetooth_calls, 0)
        self.assertEqual(runner.wireplumber_calls, 0)

    def test_setup_does_not_trust_runtime_paths_without_manager_ownership(self) -> None:
        build_package(self.fixture.package, "0.1.0")
        runner = Runner()
        manager = self.fixture.manager(runner)
        manager.install()
        for path in (
            self.fixture.module_root / "ds5bridge_gadget",
            self.fixture.module_root / "ds5bridge_vhci",
            self.fixture.project_udc,
            self.fixture.project_uac_state,
        ):
            path.mkdir(parents=True, exist_ok=True)
        write_file(self.fixture.project_uac_device, b"foreign\n", 0o600)

        with self.assertRaisesRegex(bootstrap.BootstrapError, "load the verified"):
            manager.complete_setup()

        self.assertEqual(runner.bluetooth_calls, 0)
        self.assertEqual(runner.wireplumber_calls, 0)

    def test_setup_failure_is_reported_without_changing_installed_files(self) -> None:
        release = build_package(self.fixture.package, "0.1.0")
        runner = Runner(fail_bluetooth_calls={1})
        manager = self.fixture.manager(runner)
        manager.install()
        self.fixture.mark_modules_ready()

        with self.assertRaisesRegex(bootstrap.BootstrapError, "injected Bluetooth"):
            manager.complete_setup()

        self.assertEqual(
            os.readlink(self.fixture.layout.current), f"versions/{release}"
        )
        self.assertEqual(runner.wireplumber_calls, 1)
        self.assertEqual(runner.bluetooth_calls, 1)

    def test_remove_deletes_only_system_integration_and_retains_state(self) -> None:
        release = build_package(self.fixture.package, "0.1.0")
        self.fixture.manager().install()
        settings = self.fixture.layout.state_root / "settings.json"
        cache = self.fixture.layout.state_root / "kernel/cache/retained"
        write_file(settings, b"{}\n", 0o600)
        write_file(cache, b"cache\n", 0o600)
        probe = self.fixture.module_root / "ds5bridge_probe"
        probe.mkdir(parents=True)
        runner = Runner()
        manager = self.fixture.manager(runner)

        status = manager.status()
        self.assertTrue(status["remove_available"])
        self.assertEqual(status["runtime_residue"], [])
        result = manager.remove()

        self.assertTrue(result["removed"])
        self.assertTrue(result["retained_state"])
        self.assertFalse(result["installed"])
        self.assertEqual(result["current_release"], release)
        self.assertEqual(result["remove_blocked_reason"], "not_installed")
        self.assertEqual(
            runner.events,
            [
                "stop-daemon",
                "daemon-reload",
                "restart-wireplumber",
                "restart-bluetooth",
            ],
        )
        for path in (
            self.fixture.layout.service,
            self.fixture.layout.bluetooth_dropin,
            self.fixture.layout.wireplumber_rule,
        ):
            self.assertFalse(path.exists(), str(path))
        self.assertFalse(self.fixture.layout.service_wants_link.is_symlink())
        self.assertEqual(
            os.readlink(self.fixture.layout.current), f"versions/{release}"
        )
        self.assertTrue((self.fixture.layout.versions_root / release).is_dir())
        self.assertEqual(settings.read_bytes(), b"{}\n")
        self.assertEqual(cache.read_bytes(), b"cache\n")
        self.assertTrue(probe.is_dir())

    def test_purge_is_separate_and_deletes_only_a_fully_validated_state_tree(self) -> None:
        build_package(self.fixture.package, "0.1.0")
        self.fixture.manager().install()
        self.fixture.manager().remove()
        manager = self.fixture.manager()

        status = manager.status()
        self.assertFalse(status["installed"])
        self.assertTrue(status["retained_state"])
        self.assertTrue(status["purge_available"])
        self.assertEqual(status["purge_blocked_reason"], None)
        result = manager.purge()

        self.assertTrue(result["purged"])
        self.assertFalse(result["retained_state"])
        self.assertFalse(result["purge_available"])
        self.assertEqual(result["purge_blocked_reason"], "no_retained_state")
        self.assertFalse(self.fixture.layout.state_root.exists())

    def test_deferred_uninstall_purges_external_build_scratch_without_state_root(self) -> None:
        scratch = self.fixture.layout.build_scratch_root
        builds = scratch / "kernel-builds"
        workspace = builds / ".build-5-1"
        for directory in (scratch, builds, workspace):
            directory.mkdir(parents=True, exist_ok=True)
            directory.chmod(0o700)
        write_file(
            workspace / "workspace.json",
            (
                json.dumps(
                    {
                        "schema": 1,
                        "kind": "ds5bridge_local_build",
                        "build_uid": os.geteuid(),
                        "build_gid": os.getegid(),
                    },
                    sort_keys=True,
                )
                + "\n"
            ).encode(),
            0o600,
        )
        manager = self.fixture.manager(Runner())

        status = manager.cleanup_status()
        self.assertTrue(status["retained_state"])
        result = manager.purge_for_uninstall()

        self.assertTrue(result["purged"])
        self.assertFalse(result["retained_state"])
        self.assertFalse(scratch.exists())

    def test_deferred_uninstall_uses_verified_installed_tree_after_plugin_removal(self) -> None:
        build_package(self.fixture.package, "0.1.0")
        runner = Runner()
        manager = self.fixture.manager(runner)
        manager.install()
        shutil.rmtree(self.fixture.package)

        status = manager.cleanup_status()
        self.assertTrue(status["installed"])
        self.assertTrue(status["daemon_running"])

        removed = manager.remove_for_uninstall()
        self.assertTrue(removed["removed"])
        self.assertFalse(removed["installed"])
        purged = manager.purge_for_uninstall()
        self.assertTrue(purged["purged"])
        self.assertFalse(self.fixture.layout.state_root.exists())

    def test_deferred_uninstall_can_start_only_the_verified_installed_daemon(self) -> None:
        build_package(self.fixture.package, "0.1.0")
        runner = Runner()
        manager = self.fixture.manager(runner)
        manager.install()
        runner._daemon_running = False
        shutil.rmtree(self.fixture.package)

        status = manager.start_daemon_for_uninstall()

        self.assertTrue(status["installed"])
        self.assertTrue(status["daemon_running"])
        self.assertEqual(runner.start_calls, 2)

    def test_purge_refuses_installed_integration_without_calling_systemctl(self) -> None:
        build_package(self.fixture.package, "0.1.0")
        runner = Runner()
        manager = self.fixture.manager(runner)
        manager.install()

        status = manager.status()
        self.assertFalse(status["purge_available"])
        self.assertEqual(
            status["purge_blocked_reason"], "system_integration_present"
        )
        with self.assertRaisesRegex(bootstrap.BootstrapError, "system integration"):
            manager.purge()

        self.assertEqual(runner.events, ["daemon-reload", "start-daemon"])
        self.assertTrue(self.fixture.layout.state_root.is_dir())

    def test_unknown_retained_schema_blocks_purge_before_any_deletion(self) -> None:
        build_package(self.fixture.package, "0.1.0")
        self.fixture.manager().install()
        self.fixture.manager().remove()
        lifecycle = self.fixture.layout.state_root / "lifecycle.json"
        write_file(lifecycle, b'{"schema":3,"load_policy":"manual"}\n', 0o600)
        manager = self.fixture.manager()

        status = manager.status()
        self.assertFalse(status["purge_available"])
        self.assertEqual(status["purge_blocked_reason"], "retained_state_unsafe")
        self.assertIn("schema", status["purge_error"])
        with self.assertRaisesRegex(bootstrap.BootstrapError, "purge refused"):
            manager.purge()

        self.assertTrue(lifecycle.is_file())
        self.assertTrue(self.fixture.layout.current.is_symlink())

    def test_remove_refuses_runtime_residue_before_systemctl(self) -> None:
        build_package(self.fixture.package, "0.1.0")
        self.fixture.manager().install()
        residue = self.fixture.module_root / "ds5bridge_vhci"
        residue.mkdir(parents=True)
        runner = Runner()
        manager = self.fixture.manager(runner)

        status = manager.status()
        self.assertFalse(status["remove_available"])
        self.assertEqual(status["remove_blocked_reason"], "runtime_not_empty")
        self.assertEqual(status["runtime_residue"], [str(residue)])
        with self.assertRaisesRegex(bootstrap.BootstrapError, "unload"):
            manager.remove()

        self.assertEqual(runner.events, [])
        self.assertTrue(self.fixture.layout.service.is_file())
        self.assertTrue(self.fixture.layout.service_wants_link.is_symlink())

    def test_remove_refuses_residue_created_while_stopping(self) -> None:
        build_package(self.fixture.package, "0.1.0")
        self.fixture.manager().install()

        def leave_runtime() -> None:
            self.fixture.project_gadget.mkdir(parents=True)

        runner = Runner(on_stop=leave_runtime)
        with self.assertRaisesRegex(bootstrap.BootstrapError, "remained after stopping"):
            self.fixture.manager(runner).remove()

        self.assertEqual(runner.events, ["stop-daemon"])
        self.assertTrue(self.fixture.layout.service.is_file())
        self.assertTrue(self.fixture.layout.bluetooth_dropin.is_file())
        self.assertTrue(self.fixture.layout.service_wants_link.is_symlink())

    def test_remove_stop_failure_does_not_mutate_or_start_the_daemon(self) -> None:
        build_package(self.fixture.package, "0.1.0")
        self.fixture.manager().install()
        runner = Runner(fail_stop=True, daemon_running=True)

        with self.assertRaisesRegex(bootstrap.BootstrapError, "stop failure"):
            self.fixture.manager(runner).remove()

        self.assertEqual(runner.events, ["stop-daemon"])
        self.assertEqual(runner.start_calls, 0)
        self.assertTrue(self.fixture.layout.service.is_file())
        self.assertTrue(self.fixture.layout.service_wants_link.is_symlink())

    def test_remove_bluetooth_failure_rolls_back_every_system_entry(self) -> None:
        build_package(self.fixture.package, "0.1.0")
        self.fixture.manager().install()
        expected = {
            path: path.read_bytes()
            for path in (
                self.fixture.layout.service,
                self.fixture.layout.bluetooth_dropin,
                self.fixture.layout.wireplumber_rule,
            )
        }
        runner = Runner(fail_bluetooth_calls={1})

        with self.assertRaisesRegex(bootstrap.BootstrapError, "Bluetooth restart"):
            self.fixture.manager(runner).remove()

        self.assertEqual(
            runner.events,
            [
                "stop-daemon",
                "daemon-reload",
                "restart-wireplumber",
                "restart-bluetooth",
                "daemon-reload",
                "restart-wireplumber",
                "restart-bluetooth",
            ],
        )
        self.assertEqual(runner.start_calls, 0)
        for path, contents in expected.items():
            self.assertEqual(path.read_bytes(), contents)
        self.assertEqual(
            os.readlink(self.fixture.layout.service_wants_link),
            "../ds5bridge.service",
        )
        self.assertTrue(self.fixture.manager().status()["installed"])

    def test_failed_remove_restarts_only_a_previously_accepting_daemon(self) -> None:
        build_package(self.fixture.package, "0.1.0")
        self.fixture.manager().install()
        runner = Runner(fail_bluetooth_calls={1}, daemon_running=True)

        with self.assertRaisesRegex(bootstrap.BootstrapError, "Bluetooth restart"):
            self.fixture.manager(runner).remove()

        self.assertEqual(runner.start_calls, 1)
        self.assertEqual(runner.events[-1], "start-daemon")

    def test_remove_cleans_a_stale_socket_and_its_empty_runtime_directory(self) -> None:
        build_package(self.fixture.package, "0.1.0")
        self.fixture.manager().install()
        self.fixture.runtime_socket.parent.mkdir(mode=0o755)
        endpoint = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        endpoint.bind(str(self.fixture.runtime_socket))
        endpoint.close()

        self.fixture.manager().remove()

        self.assertFalse(self.fixture.runtime_socket.parent.exists())

    def test_remove_preserves_foreign_runtime_entries_and_system_files(self) -> None:
        build_package(self.fixture.package, "0.1.0")
        self.fixture.manager().install()
        self.fixture.runtime_socket.parent.mkdir(mode=0o755)
        endpoint = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        endpoint.bind(str(self.fixture.runtime_socket))
        endpoint.close()
        foreign = self.fixture.runtime_socket.parent / "foreign"
        write_file(foreign, b"foreign\n", 0o600)
        runner = Runner()

        with self.assertRaisesRegex(bootstrap.BootstrapError, "non-empty runtime"):
            self.fixture.manager(runner).remove()

        self.assertTrue(bootstrap._socket_exists(self.fixture.runtime_socket))
        self.assertEqual(foreign.read_bytes(), b"foreign\n")
        self.assertEqual(runner.events, ["stop-daemon"])
        self.assertTrue(self.fixture.layout.service.is_file())
        self.assertTrue(self.fixture.layout.service_wants_link.is_symlink())

    def test_remove_refuses_a_non_socket_control_object(self) -> None:
        build_package(self.fixture.package, "0.1.0")
        self.fixture.manager().install()
        self.fixture.runtime_socket.parent.mkdir(mode=0o755)
        foreign = self.fixture.runtime_socket.parents[1] / "foreign"
        write_file(foreign, b"foreign\n", 0o600)
        self.fixture.runtime_socket.symlink_to("../foreign")
        runner = Runner()

        with self.assertRaisesRegex(bootstrap.BootstrapError, "non-socket runtime"):
            self.fixture.manager(runner).remove()

        self.assertTrue(self.fixture.runtime_socket.is_symlink())
        self.assertEqual(foreign.read_bytes(), b"foreign\n")
        self.assertEqual(runner.events, ["stop-daemon"])
        self.assertTrue(self.fixture.layout.service.is_file())

    def test_remove_rollback_never_overwrites_a_changed_managed_file(self) -> None:
        build_package(self.fixture.package, "0.1.0")
        self.fixture.manager().install()
        snapshot = bootstrap._snapshot_managed_file(
            self.fixture.layout.service,
            os.geteuid(),
            0o644,
        )
        bootstrap._remove_managed_snapshot(snapshot, os.geteuid())
        changed = bootstrap.MANAGED_MARKER + b"changed concurrently\n"
        write_file(self.fixture.layout.service, changed, 0o644)

        failures = bootstrap._restore_removed_files([snapshot], os.geteuid())

        self.assertEqual(len(failures), 1)
        self.assertIn("refusing to overwrite changed file", failures[0])
        self.assertEqual(self.fixture.layout.service.read_bytes(), changed)

    def test_tampered_installed_release_fails_closed(self) -> None:
        release = build_package(self.fixture.package, "0.1.0")
        manager = self.fixture.manager()
        manager.install()
        daemon = self.fixture.layout.versions_root / release / "bin/ds5bridged"
        daemon.write_bytes(daemon.read_bytes() + b"tampered")
        daemon.chmod(0o755)

        with self.assertRaisesRegex(bootstrap.BootstrapError, "hash or size"):
            manager.status()


if __name__ == "__main__":
    unittest.main()
