from __future__ import annotations

import asyncio
import importlib.util
import os
import sys
import types
import unittest
from pathlib import Path
from unittest.mock import patch


DECKY_ROOT = Path(__file__).resolve().parents[1]
PY_MODULES = DECKY_ROOT / "py_modules"
# Match Loader rather than `python -m unittest` from the plugin directory: the
# plugin root must not make helper imports succeed accidentally.
sys.path[:] = [
    entry
    for entry in sys.path
    if Path(entry or os.getcwd()).resolve() != DECKY_ROOT
]
sys.path.insert(0, str(PY_MODULES))


class Logger:
    def info(self, _message: str) -> None:
        pass


async def emit(*_arguments: object) -> None:
    pass


sys.modules.setdefault("decky", types.SimpleNamespace(logger=Logger(), emit=emit))

spec = importlib.util.spec_from_file_location("_ds5bridge_decky_backend", DECKY_ROOT / "main.py")
assert spec is not None and spec.loader is not None
main = importlib.util.module_from_spec(spec)
spec.loader.exec_module(main)


class FakeBootstrap:
    def __init__(self) -> None:
        self.status_calls = 0
        self.install_calls = 0
        self.activate_calls = 0
        self.remove_calls = 0
        self.purge_calls = 0

    def status(self) -> dict[str, object]:
        self.status_calls += 1
        return {"installed": False}

    def install(self) -> dict[str, object]:
        self.install_calls += 1
        return {"installed": True, "activation_required": True}

    def activate(self) -> dict[str, object]:
        self.activate_calls += 1
        return {"installed": True, "activation_required": False}

    def remove(self) -> dict[str, object]:
        self.remove_calls += 1
        return {"installed": False, "removed": True, "retained_state": True}

    def purge(self) -> dict[str, object]:
        self.purge_calls += 1
        return {"installed": False, "purged": True, "retained_state": False}


class BackendTests(unittest.IsolatedAsyncioTestCase):
    def test_loader_sandbox_imports_backend_only_through_py_modules(self) -> None:
        self.assertEqual(main.default_bootstrap.__module__, "ds5bridge_backend.bootstrap")
        self.assertEqual(main.default_bootstrap().layout.package_root, DECKY_ROOT)

    async def test_bootstrap_verbs_accept_no_caller_selected_values(self) -> None:
        fixed = FakeBootstrap()
        plugin = main.Plugin()
        async def inline(function):
            return function()

        with (
            patch.object(main, "default_bootstrap", return_value=fixed),
            patch.object(main.asyncio, "to_thread", new=inline),
        ):
            status = await plugin.bootstrap_status()
            install = await plugin.bootstrap_install()
            activate = await plugin.bootstrap_activate()
            remove = await plugin.bootstrap_remove()
            purge = await plugin.bootstrap_purge()

        self.assertEqual(status, {"ok": True, "status": {"installed": False}})
        self.assertEqual(
            install,
            {
                "ok": True,
                "status": {"installed": True, "activation_required": True},
            },
        )
        self.assertEqual(
            activate,
            {
                "ok": True,
                "status": {"installed": True, "activation_required": False},
            },
        )
        self.assertEqual(
            remove,
            {
                "ok": True,
                "status": {
                    "installed": False,
                    "removed": True,
                    "retained_state": True,
                },
            },
        )
        self.assertEqual(
            purge,
            {
                "ok": True,
                "status": {
                    "installed": False,
                    "purged": True,
                    "retained_state": False,
                },
            },
        )
        self.assertEqual(fixed.status_calls, 1)
        self.assertEqual(fixed.install_calls, 1)
        self.assertEqual(fixed.activate_calls, 1)
        self.assertEqual(fixed.remove_calls, 1)
        self.assertEqual(fixed.purge_calls, 1)

    async def test_plugin_unload_only_closes_the_socket_relay(self) -> None:
        fixed = FakeBootstrap()
        plugin = main.Plugin()
        with patch.object(main, "default_bootstrap", return_value=fixed):
            await plugin._unload()
        self.assertEqual(fixed.remove_calls, 0)
        self.assertEqual(fixed.purge_calls, 0)

    async def test_graceful_loader_update_waits_for_bootstrap_publication(self) -> None:
        plugin = main.Plugin()
        await plugin._bootstrap_lock.acquire()
        unloading = asyncio.create_task(plugin._unload())
        await asyncio.sleep(0)
        self.assertFalse(unloading.done())
        plugin._bootstrap_lock.release()
        await unloading


if __name__ == "__main__":
    unittest.main()
