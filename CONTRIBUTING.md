# Contribute to KalGateway

Start with a [starter issue](https://github.com/Kalmantic/KalGateway/issues?q=is%3Aopen+label%3A%22good+first+issue%22)
or describe a reproducible bug or proposed use case. Check for related issues first.
Use [private vulnerability reporting](https://github.com/Kalmantic/KalGateway/security/advisories/new)
for suspected security defects. Never include production keys or customer data.

## Local setup

Install stable Rust with rustfmt and Clippy, Node.js 24 with npm, Python 3.10+
and a C/C++ build toolchain. Docker is needed for container and edge checks.
Fork the repository, clone your fork, create a topic branch and run from the root.

```bash
(cd console && npm ci && npm run build && npm test)
cargo build --locked -p kalgateway-server --bin kalgateway
cargo test --workspace --locked
cargo test --locked -p kalgateway-server --example concurrency
```

Build the console before compiling the binary to embed the assets. Follow the
[quickstart](docs/quickstart.md#build-and-run) to run locally. The tests use fixtures
and require no provider account. See the [architecture](docs/architecture.md)
and [extension guide](docs/extending.md) for component boundaries.

## Before opening a pull request

Run the [development checks](docs/architecture.md#build-and-tests). For deployment
changes, run the [container checks](docs/deployment-tests.md#running-it). For
performance changes, follow the [benchmark guide](benchmarks/README.md), alternate
baseline and candidate builds on the same host, and include failures and regressions
alongside gains. Use `python3 benchmarks/streaming_report.py --check` for the
streaming table.

Keep each pull request focused. Describe the user impact, link the issue, list the
tests you ran and call out any skipped checks. Add a regression test for bug fixes,
redacted screenshots for UI changes and migration or rollback notes where relevant.
