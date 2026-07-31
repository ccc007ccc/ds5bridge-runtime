from __future__ import annotations

import json
import os
import socket
import sys
import tempfile
import threading
import unittest
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import patch


DECKY_ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(DECKY_ROOT / "py_modules"))

from ds5bridge_backend import uninstall  # noqa: E402


def daemon_status(
    protocol: int,
    *,
    owned: bool,
    empty: bool,
    job_running: bool = False,
) -> dict[str, object]:
    return {
        "_protocol_version": protocol,
        "system": {
            "job": {"state": "running" if job_running else "succeeded"},
            "bundle": {
                "state": "missing" if empty else "loaded_compatible",
                "udc_present": not empty,
                "uac_state_present": not empty,
                "uac_device_present": not empty,
                "ownership": {"current_boot_recorded": owned},
            }
        },
    }


class FakeBootstrap:
    def __init__(
        self,
        package_root: Path,
        *,
        installed: bool = True,
        daemon_running: bool = True,
        runtime: list[str] | None = None,
        retained: bool = True,
    ) -> None:
        self.owner = os.geteuid()
        self.layout = SimpleNamespace(package_root=package_root)
        self.installed = installed
        self.daemon_running = daemon_running
        self.runtime = list(runtime or [])
        self.retained = retained
        self.calls: list[str] = []

    def cleanup_status(self) -> dict[str, object]:
        return {
            "installed": self.installed,
            "daemon_running": self.daemon_running,
            "runtime_residue": list(self.runtime),
            "retained_state": self.retained,
        }

    def start_daemon_for_uninstall(self) -> dict[str, object]:
        self.calls.append("start")
        self.daemon_running = True
        return self.cleanup_status()

    def remove_for_uninstall(self) -> dict[str, object]:
        self.calls.append("remove")
        self.installed = False
        self.daemon_running = False
        return self.cleanup_status()

    def purge_for_uninstall(self) -> dict[str, object]:
        self.calls.append("purge")
        self.retained = False
        return self.cleanup_status()


class UninstallTests(unittest.TestCase):
    def test_current_protocols_wait_for_async_module_removal(self) -> None:
        for protocol in (16, 17):
            with self.subTest(protocol=protocol):
                bootstrap = FakeBootstrap(Path("/plugin"))
                methods: list[str] = []
                statuses = iter(
                    (
                        daemon_status(protocol, owned=True, empty=False),
                        {
                            "_protocol_version": protocol,
                            "system": {
                                "module_phase": "loaded",
                                "job": {"id": 41, "state": "running"},
                            },
                        },
                        {
                            "_protocol_version": protocol,
                            "system": {
                                "module_phase": "absent",
                                "job": {"id": 41, "state": "succeeded"},
                            },
                        },
                    )
                )

                def request(method: str) -> dict[str, object]:
                    methods.append(method)
                    if method == "status":
                        return next(statuses)
                    return {
                        "_protocol_version": protocol,
                        "job_id": 41,
                        "accepted": True,
                        "snapshot_revision": 9,
                    }

                with patch.object(uninstall.time, "sleep") as wait:
                    completed = uninstall.cleanup_installation(bootstrap, request)

                self.assertEqual(
                    methods,
                    ["status", "system.remove", "status", "status"],
                )
                wait.assert_called_once_with(uninstall.CLEANUP_IDLE_POLL_SECONDS)
                self.assertEqual(bootstrap.calls, ["remove", "purge"])
                self.assertIn("kernel_state_removed", completed)

    def test_protocol_sixteen_refuses_to_remove_userspace_after_failed_job(self) -> None:
        bootstrap = FakeBootstrap(Path("/plugin"))
        statuses = iter(
            (
                daemon_status(16, owned=True, empty=False),
                {
                    "_protocol_version": 16,
                    "system": {
                        "module_phase": "loaded",
                        "job": {
                            "id": 42,
                            "state": "failed",
                            "reason": "module_not_owned",
                            "detail": "runtime ownership could not be proven",
                        },
                    },
                },
            )
        )

        def request(method: str) -> dict[str, object]:
            if method == "status":
                return next(statuses)
            return {
                "_protocol_version": 16,
                "job_id": 42,
                "accepted": True,
                "snapshot_revision": 10,
            }

        with self.assertRaisesRegex(uninstall.UninstallError, "module_not_owned"):
            uninstall.cleanup_installation(bootstrap, request)

        self.assertEqual(bootstrap.calls, [])

    def test_protocol_fifteen_removes_modules_before_integration_and_state(self) -> None:
        bootstrap = FakeBootstrap(Path("/plugin"))
        methods: list[str] = []

        def request(method: str) -> dict[str, object]:
            methods.append(method)
            if method == "status":
                return daemon_status(15, owned=True, empty=False)
            return {"_protocol_version": 15}

        completed = uninstall.cleanup_installation(bootstrap, request)

        self.assertEqual(methods, ["status", "system.remove"])
        self.assertEqual(bootstrap.calls, ["remove", "purge"])
        self.assertEqual(
            completed,
            (
                "kernel_state_removed",
                "system_integration_removed",
                "retained_state_purged",
            ),
        )

    def test_protocol_thirteen_starts_verified_daemon_and_unloads_owned_modules(self) -> None:
        bootstrap = FakeBootstrap(
            Path("/plugin"), daemon_running=False, runtime=["/sys/module/ds5bridge_vhci"]
        )
        methods: list[str] = []

        def request(method: str) -> dict[str, object]:
            methods.append(method)
            if method == "status":
                return daemon_status(13, owned=True, empty=False)
            return {"_protocol_version": 13}

        completed = uninstall.cleanup_installation(bootstrap, request)

        self.assertEqual(methods, ["status", "system.unload"])
        self.assertEqual(bootstrap.calls, ["start", "remove", "purge"])
        self.assertIn("daemon_started_for_cleanup", completed)
        self.assertIn("kernel_modules_stopped", completed)

    def test_true_uninstall_waits_for_an_active_kernel_job(self) -> None:
        bootstrap = FakeBootstrap(Path("/plugin"))
        methods: list[str] = []
        statuses = iter(
            (
                daemon_status(15, owned=True, empty=False, job_running=True),
                daemon_status(15, owned=True, empty=False),
            )
        )

        def request(method: str) -> dict[str, object]:
            methods.append(method)
            if method == "status":
                return next(statuses)
            return {"_protocol_version": 15}

        with patch.object(uninstall.time, "sleep") as wait:
            completed = uninstall.cleanup_installation(bootstrap, request)

        self.assertEqual(methods, ["status", "status", "system.remove"])
        wait.assert_called_once_with(uninstall.CLEANUP_IDLE_POLL_SECONDS)
        self.assertIn("kernel_state_removed", completed)

    def test_legacy_foreign_runtime_refuses_before_removing_integration(self) -> None:
        bootstrap = FakeBootstrap(Path("/plugin"))

        def request(method: str) -> dict[str, object]:
            self.assertEqual(method, "status")
            return daemon_status(13, owned=False, empty=False)

        with self.assertRaisesRegex(uninstall.UninstallError, "does not own"):
            uninstall.cleanup_installation(bootstrap, request)

        self.assertEqual(bootstrap.calls, [])

    def test_control_client_ignores_events_and_accepts_fixed_response(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "control.sock"
            listener = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
            listener.bind(str(path))
            listener.listen(1)
            received: list[bytes] = []

            def serve() -> None:
                connection, _ = listener.accept()
                with connection:
                    received.append(connection.recv(4096))
                    connection.sendall(b'{"version":15,"event":"status","data":{}}\n')
                    connection.sendall(
                        b'{"version":15,"id":1,"result":{"state":"available"}}\n'
                    )

            thread = threading.Thread(target=serve)
            thread.start()
            try:
                with patch.object(uninstall, "CONTROL_SOCKET", path):
                    result = uninstall.control_request("status")
            finally:
                thread.join(timeout=2)
                listener.close()

        self.assertEqual(result["state"], "available")
        self.assertEqual(result["_protocol_version"], 15)
        self.assertEqual(
            json.loads(received[0]),
            {"id": 1, "method": "status", "params": {}},
        )

    def test_schedule_builds_independent_job_and_replacement_cancels_it(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            runtime = root / "runtime"
            plugin = root / "plugin"
            plugin.mkdir()
            bootstrap = FakeBootstrap(plugin)
            with (
                patch.object(uninstall, "_python_executable", return_value=Path("/python")),
                patch.object(uninstall.subprocess, "Popen") as launch,
            ):
                token = uninstall.schedule_cleanup(
                    bootstrap,
                    plugin_root=plugin,
                    runtime_root=runtime,
                    grace_seconds=0,
                )

            job = runtime / f"job-{token}.pyz"
            self.assertTrue(job.is_file())
            self.assertEqual(job.stat().st_mode & 0o777, 0o600)
            launch.assert_called_once()
            marker = uninstall.cancel_pending_cleanup(runtime, bootstrap.owner)
            self.assertEqual(marker["token"], token)
            self.assertFalse((runtime / "pending.json").exists())

    def test_existing_plugin_directory_cancels_claimed_update_cleanup(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            runtime = root / "runtime"
            plugin = root / "plugin"
            plugin.mkdir()
            bootstrap = FakeBootstrap(plugin, daemon_running=False)
            token = "a" * 64
            with uninstall._runtime_lock(runtime, bootstrap.owner):
                uninstall._write_marker(
                    runtime,
                    bootstrap.owner,
                    {
                        "schema": uninstall.MARKER_SCHEMA,
                        "token": token,
                        "state": "pending",
                        "job": f"job-{token}.pyz",
                    },
                )

            completed = uninstall.run_deferred_cleanup(
                token, bootstrap, plugin, runtime, 0
            )

            self.assertIsNone(completed)
            self.assertEqual(bootstrap.calls, [])
            self.assertFalse((runtime / "pending.json").exists())

    def test_absent_plugin_runs_cleanup_after_grace_period(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            runtime = root / "runtime"
            plugin = root / "missing-plugin"
            bootstrap = FakeBootstrap(plugin, daemon_running=False)
            token = "b" * 64
            with uninstall._runtime_lock(runtime, bootstrap.owner):
                uninstall._write_marker(
                    runtime,
                    bootstrap.owner,
                    {
                        "schema": uninstall.MARKER_SCHEMA,
                        "token": token,
                        "state": "pending",
                        "job": f"job-{token}.pyz",
                    },
                )

            completed = uninstall.run_deferred_cleanup(
                token, bootstrap, plugin, runtime, 0
            )

            self.assertEqual(
                completed,
                ("system_integration_removed", "retained_state_purged"),
            )
            self.assertEqual(bootstrap.calls, ["remove", "purge"])
            self.assertFalse((runtime / "pending.json").exists())


if __name__ == "__main__":
    unittest.main()
