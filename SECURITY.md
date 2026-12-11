# Security

Rust Debugbar can expose request paths, application errors, query metadata, and other operational details. Treat its output as sensitive application data.

The current implementation is a development-stage project and has not undergone an independent security review. Do not expose the debug routes to the public internet or enable them in production as-is.

## Deployment requirements

- Leave request capture and debug routes disabled outside local development unless there is a reviewed operational need.
- Place any enabled dashboard behind a private network, VPN, or trusted authentication proxy.
- Enforce network restrictions at the firewall or reverse proxy. The sample `DEBUGBAR_ALLOWED_IPS` setting is not enforced by the application.
- Do not treat the sample bearer-token check as a replacement for SSO, role-based access control, or audit logging.
- Do not collect passwords, authorization headers, cookies, API keys, personal data, or full request/response bodies.
- Set retention limits and protect stored diagnostic data.
- Review changes and test access-control behavior before using the tool in UAT or production.

## Reporting a vulnerability

Please do not publish details of an exploitable vulnerability in a public issue. Use the repository's private vulnerability reporting feature when it is enabled. Include the affected revision, impact, and reproduction steps, with secrets and personal data removed.
