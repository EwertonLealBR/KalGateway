# 12. Why Rust

## Why would a gateway be written in Rust?

A gateway is a long-running process that holds thousands of half-finished conversations open,
parses input from strangers all day, and is expected to add almost nothing to the latency of a
stream. That job description picks a language for you more than it picks a favourite: you want no
garbage collector in the middle of a stream, memory safety without a runtime, cheap concurrency,
and a binary you can put in a container and walk away from.

Rust is not the only language that can do this, and it is not free. What follows is what it buys
here, what it costs, and what KalGateway actually does with it.

## What does Rust buy a gateway?

- **No garbage collector, so no pauses in the middle of a stream.** A chat completion arrives over
  seconds as a series of small events. A collector that decides to run during one adds latency to
  the next event, and the caller sees it. Rust has no collector; memory is freed when the last owner
  lets go. Tail latency is not guaranteed — allocation and scheduling still cost — but it is not
  shaped by a stop-the-world phase.
- **Memory safety without a runtime.** A proxy parses untrusted JSON, headers and URLs on every
  request. Rust's ownership rules make use-after-free and buffer overrun compile errors rather than
  incidents, and there is no reference-counting runtime or bounds-check-eliminating JIT to pay for
  the privilege.
- **Cheap concurrency.** `tokio` tasks are state machines, not threads: a connection costs a small
  amount of memory, so the gateway can hold many streams open at once without a thread per stream.
- **Types that carry policy.** Every resource kind is a typed spec with `deny_unknown_fields`, and
  it is validated when it is written. The request path never meets a half-valid configuration,
  because the type system would not let one be built.
- **One binary, no runtime to install.** The gateway is a single executable. The image is a
  `debian:bookworm-slim` with that binary and a CA bundle: 155 MB, of which the binary is about
  12 MB.
- **Errors you cannot ignore.** A function that can fail says so, and a policy that must fail closed
  is written that way deliberately rather than by remembering to check a return value.
- **A supply chain you can gate.** `cargo deny` checks every dependency's licence, advisory status
  and source on every build, against an allowlist in `deny.toml`. The lock file holds 326 packages;
  the gate is what makes that number safe rather than frightening.

## What does it cost?

- **Compile time.** An optimised build of the workspace, with link-time optimisation and one
  codegen unit, takes about a minute on the machine in [Benchmarks](13-benchmarks.md). That is paid
  on every release build, and it is felt in CI.
- **Async complexity.** Borrowing across an `await` point is the part of Rust that takes longest to
  learn, and a proxy is almost entirely async.
- **A smaller ecosystem for anything model-shaped.** The libraries for scanning text, detecting
  personal data and running rails are Python. KalGateway does not pretend otherwise: those engines run
  as separate services and the gateway talks to them over HTTP. That is why guardrail *plugins*
  exist at all — the boundary is a consequence of the language choice, and it is a good boundary.
- **Fewer people write Rust than Go or Python.** Hiring and reviewing are harder.

## Would another language do?

A fair answer is that Go would also be a defensible choice: static binary, good concurrency, easy
deployment. What it gives up is the type-level guarantee on configuration and the absence of a
collector in the stream path; what it gains is faster compilation and a larger pool of people.
Python and Node would be quicker to write and markedly worse at holding thousands of streams with
predictable latency. A JVM language brings a mature ecosystem and a garbage collector that has to be
tuned for this workload. Rust was chosen because the properties that matter most for this job —
predictable latency on streams, memory safety on untrusted input, typed configuration, one binary —
all point the same way, and because the parts Rust is bad at are exactly the parts that belong
outside the process.

## How does KalGateway use it?

| Concern | What it is built on |
|---|---|
| Listeners and routing | `axum` on `tokio` |
| Upstream calls | `reqwest` with `rustls` — no OpenSSL, no system TLS library to patch |
| The runtime handle | `arc-swap`: readers take no lock |
| Configuration | Typed specs in `kalgateway-core`, validated at write time, unknown fields refused |
| Guardrails | `regex` with a compiled-size limit, so a careless pattern cannot eat memory |
| Secrets | `sha2` for caller-key hashes, `aes-gcm` for sealed provider secrets |
| Telemetry | `prometheus-client` for metrics, the OpenTelemetry SDK and OTLP exporter for traces and logs |
| The remote store | KalGateway's own Hrana client over `reqwest`, because libSQL's remote client pins an older TLS stack with open advisories and no patched release |
| The gate | `cargo fmt`, `cargo clippy --all-targets -D warnings`, `cargo test`, `cargo deny check`, `scripts/brand-lint.sh` |

The workspace is 15 crates and contains no `unsafe` code.

## Is Rust "the way forward"?

For a gateway, the case is not that Rust is fashionable but that the hard parts of the job —
relaying streams without pauses, parsing untrusted input safely, enforcing policy from typed
configuration, shipping one small binary — are the parts Rust is best at, and the parts Rust is
worst at are the parts that should be out of process anyway. The cost is real and shows up on every
build. It is a trade KalGateway makes on purpose.

Next: [Benchmarks](13-benchmarks.md).
