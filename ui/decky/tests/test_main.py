from __future__ import annotations

import asyncio
import sys
import types
import unittest
from pathlib import Path
from unittest.mock import patch


DECKY_ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(DECKY_ROOT))


class Logger:
    def info(self, _message: str) -> None:
        pass


async def emit(*_arguments: object) -> None:
    pass


sys.modules.setdefault("decky", types.SimpleNamespace(logger=Logger(), emit=emit))

import main  # noqa: E402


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
