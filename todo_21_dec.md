# KalGateway to-do list · 21 December 2026

**Two-week goal** — A developer can install a published release, connect a model,
send a governed request and see how quickly the first token arrives.

| Week | Focus | Milestone |
|---|---|---|
| 21–27 Dec 2026 | Adoption | A clean machine runs KalGateway without compiling Rust. |
| 28 Dec 2026 – 3 Jan 2027 | Developer experience | A new user completes setup and tests a streaming request in the console. |

## Progress · 22 December

The [website quickstart](https://www.kalmantic.com/kalgateway) is live.
[Local checks](scripts/check.sh) cover Rust, the console and the benchmark
tables. Use `bash scripts/check.sh --docker` for deployment changes.
GitHub Actions is disabled for this repository.

The v0.2.0 candidate archives passed checksum, version, readiness and login
checks on Apple Silicon and in isolated Linux containers for ARM64 and emulated
x86-64. The Linux binaries were cross-compiled and tested in the Dockerfile runtime
stage. Public pulls and native Linux downloads still need verification. The launcher
defaults to a source build until a public digest passes both platform checks.

## Week 1 · Adoption

Build images and binaries from the same
release tag. Switch the launcher to a published image only after anonymous pulls pass.

### 1. Local verification

- [x] Run the [local check script](scripts/check.sh) before pushing to main. Keep GitHub Actions disabled.
- [x] Verify Rust formatting, linting, tests, dependency checks, console build and tests, benchmark validation and edge smoke tests.
- [x] Add a container smoke test using the image built from the proposed changes. Keep publishing credentials out of the tests.
- [x] Stop local checks at the first failure. Require an approved release tag for publication.

### 2. Website quickstart

- [x] Update the [KalGateway website](https://www.kalmantic.com/kalgateway) to match the [Docker quickstart](docs/quickstart.md#one-command-docker-start). Remove the unsupported provider and route YAML and the instruction to create a local configuration file.
- [x] Show how to sign in at `http://127.0.0.1:8001/console/`, add a provider, map a model and issue a caller key restricted to that model.
- [x] Use the same model alias in the example request to `http://127.0.0.1:8080/v1/chat/completions`. Explain where to set `KALGATEWAY_KEY` and keep the admin token out of application examples.
- [ ] Follow the published instructions from an empty directory and verify readiness, a successful response and a visible usage event.

### 3. Official Docker images

- [ ] Build the [Docker image](Dockerfile) for `linux/amd64` and `linux/arm64`. Publish one multi-architecture image to `ghcr.io/kalmantic/kalgateway` with a version tag and digest.
- [ ] Test anonymous pulls, console login, a model request and restart with persistent data on both architectures. Promote the tested stable release to `latest`.
- [ ] Update the [launcher](scripts/start.sh) to pull a pinned release by default. Keep source builds available explicitly and preserve loopback bindings, credentials and existing volumes.
- [ ] Run the [launcher smoke test](scripts/start-smoke.py) against the published image. Verify fresh start, repeat launch, recovery and refusal to overwrite missing credentials for an existing database.

### 4. Downloadable binaries

- [x] Build standalone archives with the embedded console for Linux x86-64 and ARM64. Include macOS Apple Silicon if a build and test runner is available.
- [ ] Attach archives, SHA-256 checksums and platform requirements to the [GitHub release](https://github.com/Kalmantic/KalGateway/releases).
- [ ] Download each archive on its target platform, verify the checksum and test `--version`, `/readyz` and console login without Docker. Document installation, backup and rollback.

### 5. Contributor onboarding

- [x] Add `CONTRIBUTING.md` with local setup, [development checks](docs/architecture.md#build-and-tests), pull request expectations and [benchmark reproduction](benchmarks/README.md).
- [x] Add bug and feature templates, a short pull request checklist and a private vulnerability reporting path. Link them from the README.
- [x] Publish three starter issues with acceptance checks, covering a console test, an ARM64 installation check and a streaming fixture test. Coordinate streaming work with [issue #2](https://github.com/Kalmantic/KalGateway/issues/2).

**Week 1 release check** — Save the local test results, release URL, image digest and
clean-install results for each platform. Confirm the website command works while signed out of GitHub.

## Week 2 · Developer experience

Build one request flow for the playground and the wizard’s final test. The streaming
benchmark can proceed independently using a local fixture.

### 6. Model playground

- [x] Add a playground to the [console](docs/console.md) with a model selector, prompt editor, output limit, streaming toggle, Send and Stop.
- [x] Use a scoped caller key and the normal proxy policy checks. Keep credentials out of saved history, logs and copied request examples.
- [x] Show the streamed answer, time to first content, total duration, reported token counts and estimated cost. Mark unavailable usage explicitly.
- [x] Test a streamed reply, cancellation, denied model, exhausted budget and upstream timeout. Verify cancellation releases capacity and usage is accounted for.

### 7. First-run onboarding wizard

- [x] Offer a skippable, resumable flow for a new installation. Start with local Ollama and one OpenAI-compatible cloud provider.
- [x] Guide an authorized administrator through provider setup, model mapping, a restricted caller key and optional limits. Reuse existing resources on retry.
- [x] Open the configured model in the playground and offer a copyable curl example with a key placeholder. Make any paid test request an explicit user action.
- [x] Test a clean installation, an unreachable local model, invalid credentials and interrupted setup. Confirm a read-only user cannot create resources.

### 8. Streaming benchmarks

- [x] Extend the [native load client](crates/kalgateway-server/examples/concurrency.rs) and [runner](benchmarks/concurrency.py) for [issue #2](https://github.com/Kalmantic/KalGateway/issues/2). Send multiple timed SSE chunks with separate initial and inter-chunk delays.
- [x] Measure time to first token (TTFT) from request dispatch to the first nonempty content delta. Ignore headers, heartbeats and role-only events. Measure total duration through stream completion separately.
- [x] Test fragmented events, delayed first content, early disconnects, missing completion markers and cancellation. Count failed streams separately from successful latency samples.
- [x] Run the same fixture directly and through KalGateway at 8, 64 and 256 warm clients. Record p50, p95 and p99 TTFT, total duration, requests per second, failures and usage drops.
- [x] Publish raw results, commands, hardware and fixture settings in the [benchmark report](benchmarks_results.md). Rerun buffered request checks and investigate regressions above 5%.

**Week 2 demo** — From a fresh install, connect a local model, stream a response,
cancel a second request and inspect usage. Reproduce the TTFT table from saved data
and explain the difference between first content and full completion.
