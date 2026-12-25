# ADR-004: Upstream Gateway Retry & Idempotency Policy

- **Status**: Accepted (Mandatory Production Guardrail)
- **Owner**: Platform Reliability Team

## Decision

1. To prevent retry amplification storms during partial upstream brownouts, every gateway service
   MUST enforce `MAX_RETRY_ATTEMPTS = 3` with exponential backoff and full jitter.
2. Non-idempotent HTTP `POST` mutations MUST NEVER be retried automatically (`ALLOW_POST_RETRY = False`)
   unless an explicit upstream idempotency token has been negotiated.
3. Setting `MAX_RETRY_ATTEMPTS` above `3` or enabling automatic `POST` retries is a high-severity
   reliability violation.
