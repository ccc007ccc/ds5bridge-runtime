from __future__ import annotations

import hashlib
import json
import os
import shutil
import socket
import sys
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch


DECKY_ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(DECKY_ROOT))

import bootstrap  # noqa: E402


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
        fail_activation: bool = False,
    ) -> None:
        self.calls = 0
        self.activate_calls = 0
        self.fail_calls = fail_calls or set()
        self.fail_activation = fail_activation

    def daemon_reload(self) -> None:
        self.calls += 1
        if self.calls in self.fail_calls:
            raise bootstrap.BootstrapError("injected daemon-reload failure")

    def activate(self) -> None:
        self.activate_calls += 1
        if self.fail_activation:
            raise bootstrap.BootstrapError("injected activation failure")


class Fixture:
    def __init__(self) -> None:
        self.temporary = tempfile.TemporaryDirectory()
        self.root = Path(self.temporary.name)
        self.package = self.root / "package"
        self.package.mkdir(mode=0o755)
        self.state_parent = self.root / "var/lib"
        self.systemd = self.root / "etc/systemd/system"
        self.xdg = self.root / "etc/xdg"
        self.runtime_socket = self.root / "run/ds5bridge/control.sock"
        for directory in (self.state_parent, self.systemd, self.xdg):
            directory.mkdir(parents=True, mode=0o755)
            directory.chmod(0o755)
        self.layout = bootstrap.Layout(
            self.package,
            state_parent=self.state_parent,
            systemd_root=self.systemd,
            xdg_root=self.xdg,
            runtime_socket=self.runtime_socket,
        )

    def close(self) -> None:
        self.temporary.cleanup()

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

    def test_fresh_install_is_versioned_enabled_and_not_started(self) -> None:
        release_id = build_package(self.fixture.package, "0.1.0")
        runner = Runner()
        manager = self.fixture.manager(runner)

        self.assertFalse(manager.status()["installed"])
        result = manager.install()

        self.assertTrue(result["installed"])
        self.assertTrue(result["changed"])
        self.assertTrue(result["activation_required"])
        self.assertFalse(result["daemon_running"])
        self.assertEqual(runner.calls, 1)
        self.assertEqual(
            os.readlink(self.fixture.layout.current), f"versions/{release_id}"
        )
        self.assertEqual(
            os.readlink(self.fixture.layout.service_wants_link),
            "../ds5bridge.service",
        )
        self.assertFalse(self.fixture.runtime_socket.exists())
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
        runner = Runner({1})
        manager = self.fixture.manager(runner)
        with self.assertRaisesRegex(bootstrap.BootstrapError, "injected"):
            manager.install()

        self.assertEqual(runner.calls, 2)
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

    def test_running_daemon_blocks_a_release_switch(self) -> None:
        first = build_package(self.fixture.package, "0.1.0", b"one")
        self.fixture.manager().install()
        build_package(self.fixture.package, "0.2.0", b"two")
        with patch.object(bootstrap, "_socket_exists", return_value=True):
            with self.assertRaisesRegex(bootstrap.BootstrapError, "daemon is running"):
                self.fixture.manager().install()

        self.assertEqual(
            os.readlink(self.fixture.layout.current), f"versions/{first}"
        )

    def test_a_stale_socket_name_is_not_reported_as_a_running_daemon(self) -> None:
        self.fixture.runtime_socket.parent.mkdir(parents=True)
        endpoint = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        endpoint.bind(str(self.fixture.runtime_socket))
        endpoint.close()

        self.assertTrue(bootstrap._socket_exists(self.fixture.runtime_socket))
        self.assertFalse(bootstrap._daemon_accepting(self.fixture.runtime_socket))

    def test_explicit_activation_revalidates_and_restarts_fixed_units(self) -> None:
        build_package(self.fixture.package, "0.1.0")
        runner = Runner()
        manager = self.fixture.manager(runner)
        manager.install()

        with patch.object(bootstrap, "_daemon_accepting", return_value=True):
            result = manager.activate()

        self.assertTrue(result["installed"])
        self.assertTrue(result["activated"])
        self.assertFalse(result["activation_required"])
        self.assertEqual(runner.calls, 1)
        self.assertEqual(runner.activate_calls, 1)

    def test_production_activation_has_no_caller_selected_systemd_target(self) -> None:
        runner = object.__new__(bootstrap.SystemctlRunner)
        runner.systemctl = Path("/usr/bin/systemctl")
        with patch.object(bootstrap.subprocess, "run") as execute:
            execute.return_value.returncode = 0
            execute.return_value.stderr = b""
            runner.activate()

        self.assertEqual(
            execute.call_args.args[0],
            [
                "/usr/bin/systemctl",
                "restart",
                "bluetooth.service",
                "ds5bridge.service",
            ],
        )
        self.assertNotIn("shell", execute.call_args.kwargs)

    def test_activation_refuses_an_incomplete_installation(self) -> None:
        build_package(self.fixture.package, "0.1.0")

        with self.assertRaisesRegex(bootstrap.BootstrapError, "not installed"):
            self.fixture.manager().activate()

    def test_activation_failure_is_reported_without_changing_files(self) -> None:
        release = build_package(self.fixture.package, "0.1.0")
        self.fixture.manager().install()
        runner = Runner(fail_activation=True)

        with self.assertRaisesRegex(bootstrap.BootstrapError, "injected activation"):
            self.fixture.manager(runner).activate()

        self.assertEqual(
            os.readlink(self.fixture.layout.current), f"versions/{release}"
        )
        self.assertEqual(runner.activate_calls, 1)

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
