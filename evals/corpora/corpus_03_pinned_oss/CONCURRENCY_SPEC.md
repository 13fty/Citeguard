# Concurrency & Cache Stampede Specification (`corpus_03_pinned_oss`)

1. **Lock Scope Rule (`CS-01`)**: `AsyncTTLCache` MUST NOT hold its global `_lock` while awaiting slow upstream `loader()` coroutines; concurrent cache misses on distinct keys must not serialize behind a single slow I/O call.
2. **Bounded Retry Queue (`CS-02`)**: `RetryDispatcher` MUST enforce a bounded `asyncio.Queue(maxsize=...)` (at most `1024` items) and apply exponential backoff between retries rather than tight `sleep(0)` loops.
