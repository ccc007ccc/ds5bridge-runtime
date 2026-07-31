"""Cross-check a generated Decky payload with the production Python reader."""

from __future__ import annotations

import os
import sys
import tempfile
from pathlib import Path


class NoopRunner:
    """Exercise publication without talking to the host systemd instance."""

    def __init__(self, instances: object) -> None:
        self.calls = 0
        self.start_calls = 0
        self.running = False
        self.instances = instances

    def daemon_reload(self) -> None:
        self.calls += 1

    def stop_daemon(self) -> None:
        self.running = False

    def start_daemon(self) -> None:
        self.start_calls += 1
        self.running = True

    def daemon_running(self, _socket_path: Path) -> bool:
        return self.running

    def service_instances(self, _desktop_uid: int) -> object:
        return self.instances

    def restart_wireplumber(self, _desktop_uid: int) -> None:
        raise AssertionError("payload verification must not restart WirePlumber")

    def restart_bluetooth(self) -> None:
        raise AssertionError("payload verification must not restart Bluetooth")


def main() -> None:
    if len(sys.argv) != 2:
        raise SystemExit("usage: verify-payload.py STAGED_PLUGIN")
    package = Path(sys.argv[1]).absolute()
    # Match Decky's SandboxedPlugin exactly: the plugin root is not importable;
    # only the packaged py_modules directory is appended to sys.path.
    sys.path.append(str(package / "py_modules"))
    from ds5bridge_backend.bootstrap import (
        Bootstrap,
        Layout,
        ServiceInstances,
        default_bootstrap,
    )

    backend_path = Path(sys.modules[Bootstrap.__module__].__file__).resolve()
    if package not in backend_path.parents:
        raise RuntimeError(f"backend resolved outside staged plugin: {backend_path}")
    default = default_bootstrap()
    if default.layout.package_root != package:
        raise RuntimeError(
            f"production bootstrap resolved {default.layout.package_root}, expected {package}"
        )

    with tempfile.TemporaryDirectory() as temporary:
        root = Path(temporary)
        state_parent = root / "var/lib"
        systemd_root = root / "etc/systemd/system"
        xdg_root = root / "etc/xdg"
        for directory in (state_parent, systemd_root, xdg_root):
            directory.mkdir(parents=True, mode=0o755)
            directory.chmod(0o755)
        boot_id = root / "proc/sys/kernel/random/boot_id"
        boot_id.parent.mkdir(parents=True, mode=0o755)
        boot_id.write_text("00000000-0000-4000-8000-000000000001\n")
        boot_id.chmod(0o444)
        runner = NoopRunner(ServiceInstances("1" * 32, "2" * 32))
        manager = Bootstrap(
            Layout(
                package,
                state_parent=state_parent,
                systemd_root=systemd_root,
                xdg_root=xdg_root,
                runtime_socket=root / "run/ds5bridge/control.sock",
                boot_id_path=boot_id,
                desktop_uid=1000,
            ),
            expected_owner=os.geteuid(),
            architecture="x86_64",
            runner=runner,
            require_root=False,
        )
        before = manager.status()
        installed = manager.install()
        if (
            before["installed"]
            or not installed["installed"]
            or runner.calls != 1
            or runner.start_calls != 1
            or not installed["daemon_running"]
        ):
            raise RuntimeError("production payload did not complete one isolated publication")
    print(f"verified Decky bootstrap payload {installed['package_release']}")


if __name__ == "__main__":
    main()
