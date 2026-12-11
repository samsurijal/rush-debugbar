# Contributing

Thanks for taking the time to contribute.

## Development

1. Check existing issues before starting work on a large change.
2. Keep request instrumentation opt-in and avoid collecting secrets or personal data.
3. Add tests for behavior changes. Include regression tests for bug fixes where practical.
4. Run the project checks:

   ```bash
   cargo fmt --all -- --check
   cargo clippy --all-targets --all-features -- -D warnings
   cargo test --all-targets --all-features
   ```

5. Update the documentation when configuration, public APIs, or collected fields change, and add an entry to `CHANGELOG.md` under "Unreleased".
6. Optional integrations belong behind a Cargo feature. Check that the crate still builds with `--no-default-features`.

## Pull requests

Describe the reason for the change, the affected components, and how it was tested. Call out changes that affect security, privacy, compatibility, or runtime overhead.

## Sensitive information

Do not commit tokens, database URLs, credentials, customer data, or unredacted production logs. For security issues, follow [SECURITY.md](SECURITY.md) rather than opening a public issue.
