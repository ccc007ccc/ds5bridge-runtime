"""Decky's backend: a pipe to the control socket plus fixed host lifecycle.

During normal use this file is only a byte pipe and knows no daemon method
names. Independently of that socket, Decky exposes fixed argument-free verbs
for the bundled manifest-verified bootstrap: status, install, daemon recovery
and first-setup completion. Plugin removal belongs exclusively to Decky Loader.
Because Loader invokes the same backend uninstall hook during updates, that hook
schedules a delayed cleanup which a replacement plugin cancels from ``_main``.

Decky runs this as root, so opening the socket needs no escalation. The daemon
is never started implicitly on panel load. A confirmed install starts only the
management daemon; the separately confirmed setup verb is the only normal UI
path that refreshes Bluetooth and WirePlumber -- see `docs/ARCHITECTURE.md`.
"""

import asyncio
import os
from collections.abc import Callable

import decky

from ds5bridge_backend.bootstrap import BootstrapError, default_bootstrap
from ds5bridge_backend.uninstall import (
    UninstallError,
    cancel_pending_cleanup,
    schedule_cleanup,
)

# The daemon has taken a --socket argument since it was written; this is the
# other half of it, so a developer can point a shell at a daemon from their
# working tree rather than only at a system one.
SOCKET_PATH = os.environ.get("DS5BRIDGE_SOCKET", "/run/ds5bridge/control.sock")


def _bootstrap_summary(status: dict[str, object]) -> str:
    fields = (
        "package_version",
        "current_release",
        "installed",
        "update_available",
        "daemon_running",
        "integration_active",
    )
    return " ".join(f"{field}={status.get(field, '-')}" for field in fields)


class Plugin:
    def __init__(self) -> None:
        self._reader: asyncio.StreamReader | None = None
        self._writer: asyncio.StreamWriter | None = None
        self._pump: asyncio.Task | None = None
        self._connection_id: str | None = None
        self._generation = 0
        self._connection_lock = asyncio.Lock()
        self._bootstrap_lock = asyncio.Lock()

    async def _run_bootstrap(
        self,
        operation: str,
        error_code: str,
        execute: Callable[[], dict[str, object]],
    ) -> dict[str, object]:
        async with self._bootstrap_lock:
            decky.logger.info(
                f"ds5bridge bootstrap operation={operation} state=started"
            )
            try:
                status = await asyncio.to_thread(execute)
            except (BootstrapError, OSError, ValueError) as error:
                decky.logger.error(
                    f"ds5bridge bootstrap operation={operation} "
                    f"state=failed error={error}"
                )
                return {
                    "ok": False,
                    "error_code": error_code,
                    "error": str(error),
                }
            decky.logger.info(
                f"ds5bridge bootstrap operation={operation} state=succeeded "
                f"{_bootstrap_summary(status)}"
            )
            return {"ok": True, "status": status}

    async def bootstrap_status(self) -> dict:
        """Inspect only the fixed packaged payload and fixed system targets."""
        return await self._run_bootstrap(
            "status",
            "bootstrap_status_failed",
            lambda: default_bootstrap().status(),
        )

    async def bootstrap_install(self) -> dict:
        """Install the bundled payload; accepts no caller-selected input."""
        return await self._run_bootstrap(
            "install",
            "bootstrap_install_failed",
            lambda: default_bootstrap().install(),
        )

    async def bootstrap_start(self) -> dict:
        """Start only the fixed management daemon; do not touch Bluetooth."""
        return await self._run_bootstrap(
            "start",
            "bootstrap_start_failed",
            lambda: default_bootstrap().start(),
        )

    async def bootstrap_complete_setup(self) -> dict:
        """Refresh WirePlumber and Bluetooth after the modules are loaded."""
        return await self._run_bootstrap(
            "complete_setup",
            "bootstrap_setup_failed",
            lambda: default_bootstrap().complete_setup(),
        )

    async def connect(self, connection_id: str) -> dict:
        """Open the socket and start forwarding lines to the panel.

        Reconnection is deliberately not attempted here: the shared TypeScript
        client already owns the backoff schedule and the states that describe a
        daemon which is not running. A second opinion about whether we are
        connected is exactly the divergence this arrangement prevents.
        """
        self._generation += 1
        generation = self._generation
        async with self._connection_lock:
            if generation != self._generation:
                return {"ok": False, "error": "stale connection attempt"}
            await self._close_current()
            if not os.path.exists(SOCKET_PATH):
                return {
                    "ok": False,
                    "error": f"the bridge daemon is not running ({SOCKET_PATH})",
                }
            try:
                reader, writer = await asyncio.open_unix_connection(SOCKET_PATH)
            except OSError as error:
                return {"ok": False, "error": f"cannot reach {SOCKET_PATH}: {error}"}
            if generation != self._generation:
                writer.close()
                await writer.wait_closed()
                return {"ok": False, "error": "stale connection attempt"}
            self._reader, self._writer = reader, writer
            self._connection_id = connection_id
            self._pump = asyncio.create_task(
                self._forward(generation, connection_id, reader)
            )
            return {"ok": True}

    async def _forward(
        self, generation: int, connection_id: str, reader: asyncio.StreamReader | None
    ) -> None:
        if reader is None:
            return
        try:
            while True:
                line = await reader.readline()
                if not line:
                    break
                if (
                    self._generation != generation
                    or self._connection_id != connection_id
                ):
                    return
                await decky.emit(
                    "control-line", connection_id, line.decode("utf-8", "replace")
                )
        except (OSError, asyncio.CancelledError):
            pass
        finally:
            if self._generation == generation and self._connection_id == connection_id:
                # Told to the panel rather than left silent: the client needs
                # to know to start reconnecting.
                await decky.emit(
                    "control-closed", connection_id, "the daemon closed the connection"
                )

    async def send(self, connection_id: str, line: str) -> dict:
        if self._connection_id != connection_id:
            return {"ok": False, "error": "stale connection"}
        writer = self._writer
        if writer is None:
            return {"ok": False, "error": "not connected"}
        try:
            writer.write(line.encode("utf-8"))
            await writer.drain()
        except OSError as error:
            return {"ok": False, "error": str(error)}
        return {"ok": True}

    async def close(self, connection_id: str) -> dict:
        async with self._connection_lock:
            if self._connection_id != connection_id:
                return {"ok": True}
            self._generation += 1
            await self._close_current()
        return {"ok": True}

    async def _close_current(self) -> None:
        self._connection_id = None
        pump = self._pump
        self._pump = None
        if pump is not None:
            pump.cancel()
            try:
                await pump
            except asyncio.CancelledError:
                pass
        if self._writer is not None:
            try:
                self._writer.close()
                await self._writer.wait_closed()
            except OSError:
                pass
        self._reader = None
        self._writer = None

    async def _main(self) -> None:
        try:
            cancelled = cancel_pending_cleanup()
        except (OSError, ValueError, UninstallError) as error:
            decky.logger.error(f"cannot cancel deferred DS5Bridge cleanup: {error}")
        else:
            if cancelled is not None:
                decky.logger.info("cancelled deferred cleanup during plugin replacement")
        decky.logger.info("ds5bridge plugin loaded")

    async def _unload(self) -> None:
        # The daemon is left running: the panel closing is not a reason to hand
        # the user's controller back mid-game. A graceful Loader update also
        # waits for an in-flight fixed bootstrap transaction rather than
        # terminating it between two atomic publications.
        async with self._bootstrap_lock:
            pass
        async with self._connection_lock:
            self._generation += 1
            await self._close_current()
        decky.logger.info("ds5bridge plugin unloaded")

    async def _uninstall(self) -> None:
        """Schedule cleanup only if no replacement plugin starts afterwards."""

        async with self._bootstrap_lock:
            try:
                token = schedule_cleanup(default_bootstrap())
            except (BootstrapError, OSError, ValueError, UninstallError) as error:
                decky.logger.error(f"cannot schedule DS5Bridge uninstall cleanup: {error}")
                raise
        decky.logger.info(f"scheduled deferred DS5Bridge cleanup {token[:12]}")
