"""Async TTL cache snapshot containing a global lock-held-across-await bottleneck."""

from __future__ import annotations

import asyncio
import time
from collections.abc import Awaitable, Callable


class AsyncTTLCache:
    """In-memory async TTL cache."""

    def __init__(self, ttl_seconds: float = 60.0) -> None:
        self._ttl = ttl_seconds
        self._lock = asyncio.Lock()
        self._entries: dict[str, tuple[float, str]] = {}

    async def get_or_load(self, key: str, loader: Callable[[str], Awaitable[str]]) -> str:
        # DEFECT CS-01: Global lock is held across arbitrary network I/O await loader(key)!
        async with self._lock:
            now = time.monotonic()
            cached = self._entries.get(key)
            if cached is not None and cached[0] > now:
                return cached[1]
            fresh_value = await loader(key)
            self._entries[key] = (now + self._ttl, fresh_value)
            return fresh_value
