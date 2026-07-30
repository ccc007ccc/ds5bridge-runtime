"""Cross-check a generated Decky payload with the production Python reader."""

from __future__ import annotations

import os
import sys
import tempfile
from pathlib import Path


class NoopRunner:
    """Exercise publication without talking to the host systemd instance."""

    def __init__(self) -> None:
        self.calls = 0

    def daemon_reload(self) -> None:
        self.calls += 1


def main() -> None:
    if len(sys.argv) != 2:
        raise SystemExit("usage: verify-payload.py STAGED_PLUGIN")
    package = Path(sys.argv[1]).absolute()
    # Match Decky's SandboxedPlugin exactly: the plugin root is not importable;
    # only the packaged py_modules directory is appended to sys.path.
    sys.path.append(str(package / "py_modules"))
    from ds5bridge_backend.bootstrap import Bootstrap, Layout, default_bootstrap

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
        runner = NoopRunner()
        manager = Bootstrap(
            Layout(
                package,
                state_parent=state_parent,
                systemd_root=systemd_root,
                xdg_root=xdg_root,
                runtime_socket=root / "run/ds5bridge/control.sock",
            ),
            expected_owner=os.geteuid(),
            architecture="x86_64",
            runner=runner,
            require_root=False,
        )
        before = manager.status()
        installed = manager.install()
        if before["installed"] or not installed["installed"] or runner.calls != 1:
            raise RuntimeError("production payload did not complete one isolated publication")
    print(f"verified Decky bootstrap payload {installed['package_release']}")


if __name__ == "__main__":
    main()
