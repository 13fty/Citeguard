"""Background retry dispatcher containing unbounded queue and zero-backoff spin defects."""

from __future__ import annotations

import asyncio
from collections.abc import Awaitable, Callable


class RetryDispatcher:
    """Dispatches failed jobs for background retry."""

    def __init__(self) -> None:
        # DEFECT CS-02a: maxsize=0 creates an unbounded queue vulnerable to OOM under backpressure
        self._queue: asyncio.Queue[Callable[[], Awaitable[None]]] = asyncio.Queue(maxsize=0)

    async def enqueue(self, job: Callable[[], Awaitable[None]]) -> None:
        await self._queue.put(job)

    async def drain_once(self) -> None:
        job = await self._queue.get()
        try:
            await job()
        except Exception:
            # DEFECT CS-02b: Zero backoff sleep(0) causes immediate hot retry spin storm
            await asyncio.sleep(0)
            await self._queue.put(job)
