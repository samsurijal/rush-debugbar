# Security

Rust Debugbar exposes request paths, headers, bodies, SQL statements, log output, backtraces and process details. Treat everything it collects as sensitive application data.

The project has not had an independent security review. Do not expose the debug routes to the public internet, and do not enable the debugbar in production.

## What the debugbar does for you

- **Redaction.** Before anything is stored, credentials are removed from headers (`Authorization`, `Cookie`, `Set-Cookie`, API keys, CSRF tokens), and sensitive fields (passwords, tokens, secrets, session ids, card numbers and similar) are removed from query strings, JSON bodies, form bodies, `tracing` fields and outgoing URLs.
- **Allowlist.** `DEBUGBAR_ALLOWED_IPS` is enforced on every debug route. Outside development it is required. In development with no allowlist, only loopback clients are accepted. `X-Forwarded-For` is only read when the socket peer is listed in `DEBUGBAR_TRUSTED_PROXIES`, and a malformed chain denies access.
- **Token.** The data endpoints require `Authorization: Bearer <DEBUGBAR_TOKEN>` when a token is set, and a token of at least 32 characters is mandatory outside development. Tokens are compared in constant time.
- **Per-record keys.** When toolbar injection is on, each response carries a random key that grants read access to that one record and lets the browser attach telemetry to it. It does not open the list, stream, info or clear endpoints.
- **EXPLAIN restrictions.** EXPLAIN only runs in development, only for statements already in the history, only for single `SELECT` or `WITH` statements, inside a read-only transaction with a 5-second timeout.
- **Expiry.** `DEBUGBAR_EXPIRES_AT` closes the debugbar at a fixed time. An unparseable value keeps it closed.
- **Audit log.** `DEBUGBAR_AUDIT_LOG` records every access to the debug routes with client address, path and status.

## What you still need to do

- Keep the debugbar disabled in production.
- In UAT, put it behind a VPN or an authenticated reverse proxy, set a short expiry and enable the audit log.
- Leave toolbar injection off (`DEBUGBAR_INJECT=false`) on shared environments unless testers need it. Anyone who receives a page also receives the key to its record.
- Serve the application with `into_make_service_with_connect_info::<SocketAddr>()`. Without it, the client address is unknown and the allowlist denies every request outside development.
- Review what your handlers log. Redaction is based on field names and cannot recognize secrets stored under unusual names or inside free text.
- Protect `DEBUGBAR_STORAGE_PATH` and `DEBUGBAR_AUDIT_LOG` like any other file that holds application data.

## Reporting a vulnerability

Please do not publish details of an exploitable vulnerability in a public issue. Use the repository's private vulnerability reporting feature, or contact the maintainer through GitHub. Include the affected version, impact and reproduction steps, with secrets and personal data removed.
