"""Bridge presence: hold the daemon's `/ws/bridge` socket so the UI sees a running session.

The pump connects as soon as the bridge starts and reports `hook` mode: this Claude Code
session sees UI events through the UserPromptSubmit hook (`telemetry-nerd pending`), never
pushed. The daemon delivers over `/ws/bridge` only to push-mode bridges (the pi extension),
so a hook-mode bridge is presence only and any `deliver` frame is ignored.
"""

from __future__ import annotations

import logging
from typing import Any
from urllib.parse import urlencode, urlsplit

import anyio
import orjson
import websockets

log = logging.getLogger(__name__)

BACKOFF_S = 1.0
MAX_BACKOFF_S = 30.0
OPEN_TIMEOUT_S = 5.0


class PresencePump:
    """Presence over the daemon's `/ws/bridge`; reconnects with backoff, re-reporting each time."""

    def __init__(
        self, daemon_url: str, consumer: str = "claude", *, backoff_s: float = BACKOFF_S
    ) -> None:
        self._daemon_url = daemon_url.rstrip("/")
        self._consumer = consumer
        self._backoff_s = backoff_s

    async def run(self) -> None:
        """Run until cancelled."""
        backoff = self._backoff_s
        while True:
            try:
                async with websockets.connect(self._ws_url(), open_timeout=OPEN_TIMEOUT_S) as ws:
                    backoff = self._backoff_s
                    await self._session(ws)
            # a dropped socket (daemon restart, 1011) must never leave run(): run_bridge's task
            # group would close the stdio session ("Connection closed" in Claude Code, kpa9)
            except (websockets.WebSocketException, OSError) as e:
                log.warning("presence pump: %s; reconnecting in %.1fs", e, backoff)
            await anyio.sleep(backoff)
            backoff = min(backoff * 2, MAX_BACKOFF_S)

    async def _session(self, ws: Any) -> None:
        # text frame: the daemon reads `/ws/bridge` frames as text
        await ws.send(orjson.dumps({"type": "hello", "mode": "hook"}).decode())
        async for message in ws:
            log.warning("presence pump: ignoring frame %.80r", message)

    def _ws_url(self) -> str:
        parts = urlsplit(self._daemon_url)
        scheme = "wss" if parts.scheme == "https" else "ws"
        return f"{scheme}://{parts.netloc}/ws/bridge?{urlencode({'consumer': self._consumer})}"
