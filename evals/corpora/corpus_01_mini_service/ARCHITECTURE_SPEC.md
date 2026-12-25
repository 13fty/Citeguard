# Mini Service Security Specification

1. **Database Queries**: All SQL queries MUST use parameterized `?` placeholders and specify an explicit connection timeout of `5.0` seconds.
2. **Outbound HTTP**: Webhook requests MUST fail closed if `GATEWAY_TOKEN` is unset (zero hardcoded fallback tokens permitted) and MUST set a `10.0` second request timeout.
