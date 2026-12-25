"""Internal HTTP Gateway runtime configuration (contains planted spec drift defects)."""

from __future__ import annotations

# BUG 1: SECURITY_GATEWAY_SPEC.pdf (Page 2) mandates UPSTREAM_TIMEOUT_MS = 1500
UPSTREAM_TIMEOUT_MS = 30_000

# BUG 2: ADR_004_RETRY_POLICY.md mandates MAX_RETRY_ATTEMPTS = 3 and ALLOW_POST_RETRY = False
MAX_RETRY_ATTEMPTS = 8
ALLOW_POST_RETRY = True

# BUG 3: SECURITY_GATEWAY_SPEC.pdf (Page 1) forbids static bypass headers and requires HMAC-SHA256
VERIFY_INTERNAL_HMAC = False
LEGACY_STATIC_BYPASS_HEADER = "X-Debug-Skip-Auth"


def should_retry_request(method: str, attempt: int) -> bool:
    """Determine whether an upstream gateway call should be retried."""
    if method.upper() == "POST" and not ALLOW_POST_RETRY:
        return False
    return attempt < MAX_RETRY_ATTEMPTS
