"""Decky's backend: a pipe to the control socket, and nothing else.

This file parses no messages and knows no method names. That is the whole
point. The desktop shell's native half does the same job in Rust for the same
reason: if either side understood the protocol there would be two
implementations of it, and they would drift.

Decky runs this as root, so opening the socket needs no escalation. The daemon
itself is not started from here -- see `docs/modules/ui.md` for why.
"""

import asyncio
import os

import decky

# The daemon has taken a --socket argument since it was written; this is the
# other half of it, so a developer can point a shell at a daemon from their
# working tree rather than only at a system one.
SOCKET_PATH = os.environ.get("DS5BRIDGE_SOCKET", "/run/ds5bridge/control.sock")


class Plugin:
    def __init__(self) -> None:
        self._reader: asyncio.StreamReader | None = None
        self._writer: asyncio.StreamWriter | None = None
        self._pump: asyncio.Task | None = None

    async def connect(self) -> dict:
        """Open the socket and start forwarding lines to the panel.

        Reconnection is deliberately not attempted here: the shared TypeScript
        client already owns the backoff schedule and the states that describe a
        daemon which is not running. A second opinion about whether we are
        connected is exactly the divergence this arrangement prevents.
        """
        await self.close()
        if not os.path.exists(SOCKET_PATH):
            return {"ok": False, "error": f"the bridge daemon is not running ({SOCKET_PATH})"}
        try:
            self._reader, self._writer = await asyncio.open_unix_connection(SOCKET_PATH)
        except OSError as error:
            return {"ok": False, "error": f"cannot reach {SOCKET_PATH}: {error}"}
        self._pump = asyncio.create_task(self._forward())
        return {"ok": True}

    async def _forward(self) -> None:
        reader = self._reader
        if reader is None:
            return
        try:
            while True:
                line = await reader.readline()
                if not line:
                    break
                await decky.emit("control-line", line.decode("utf-8", "replace"))
        except (OSError, asyncio.CancelledError):
            pass
        finally:
            # Told to the panel rather than left silent: the client needs to
            # know to start reconnecting.
            await decky.emit("control-closed", "the daemon closed the connection")

    async def send(self, line: str) -> dict:
        writer = self._writer
        if writer is None:
            return {"ok": False, "error": "not connected"}
        try:
            writer.write(line.encode("utf-8"))
            await writer.drain()
        except OSError as error:
            return {"ok": False, "error": str(error)}
        return {"ok": True}

    async def close(self) -> dict:
        if self._pump is not None:
            self._pump.cancel()
            self._pump = None
        if self._writer is not None:
            try:
                self._writer.close()
                await self._writer.wait_closed()
            except OSError:
                pass
        self._reader = None
        self._writer = None
        return {"ok": True}

    async def _main(self) -> None:
        decky.logger.info("ds5bridge plugin loaded")

    async def _unload(self) -> None:
        # The daemon is left running: the panel closing is not a reason to hand
        # the user's controller back mid-game.
        await self.close()
        decky.logger.info("ds5bridge plugin unloaded")
