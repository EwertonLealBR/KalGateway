# Reproduce the gateway comparison

Use [the side-by-side report](../benchmarks_results.md) to compare KalGateway, LiteLLM,
Portkey and Bifrost on the same synthetic HTTP request. The direct upstream provides a
reference for client and network costs. Choose the data that matches the question.

| Question | Evidence |
|---|---|
| How fast does a gateway start and handle one request at a time? | [Docker comparison](results.json) |
| How do throughput and tail latency change after clients connect? | [Warm Docker runs at 8, 64 and 256 clients](warm.json) |
| What happens under one CPU and 256 MiB? | [Edge](edge-control.json) and [edge with Scope and Watch](edge-watch.json) |
| How quickly can clients reconnect together after an outage? | [Synchronized bursts](../benchmarks_results.md#burst-and-queue-follow-up) |
| What changed between KalGateway builds? | [Native paired runs](../benchmarks_results.md#native-regression-checks) |

The native runner uses a different upstream, load generator and network. Keep native
numbers separate from the cross-gateway rankings.

## Running it

Use Python 3 and Docker. From the repository root, run one benchmark at a time. Use a quiet host and keep image IDs fixed when comparing changes. Tags can move. The runner uses a private Docker network with fixed names and publishes only on loopback. It refuses to reuse existing benchmark containers or the KalGateway volume.

```sh
mkdir -p target
docker pull python:3.13-slim
docker pull ghcr.io/berriai/litellm:main-latest
docker pull portkeyai/gateway:latest
docker pull maximhq/bifrost:latest

python3 benchmarks/run.py --out target/comparison.json
python3 benchmarks/run.py --no-build --warm-only --out target/warm.json
python3 benchmarks/run.py --no-build --edge --out target/edge.json
python3 benchmarks/run.py --no-build --edge --monitor --out target/edge-watch.json
python3 benchmarks/validate.py target/comparison.json target/warm.json target/edge.json target/edge-watch.json
```

The first command that invokes the runner builds the image. All subsequent passes reuse
it. To repeat the standard comparison, use `--no-build --out target/repeat.json`.
Use `--kalgateway-image NAME` consistently across the four passes for a custom tag.
Pass that same tag to `burst.py` with `--image NAME`.
The tags in the pull commands are mutable. Check the full SHA-256 image IDs against
the JSON records before treating a run as a repeat of the published versions.

Use `--kalgateway-only` to skip other gateways. The edge profile runs KalGateway with [edge.yaml](../deploy/edge.yaml), one CPU, 256 MiB, no extra swap, a read-only root and 1, 4 and 8 workers. The client and upstream are outside those limits. The harness normally cleans up the network, volume and remaining containers on exit. Use `--keep` for diagnosis.

Use `--edge --monitor` to enable Scope and Watch with the default local rules and no
model. The runner checks both features in authenticated gateway status. A short run
measures proxy instrumentation and idle monitoring memory. It does not exercise
long-window rule evaluation, a separate MCP client, console polling or paid model calls.

## What each pass measures

| Pass | Workload |
|---|---|
| Sequential | 50 warm-ups, then 500 requests on one persistent connection |
| New TCP connection | 250 requests including connect time |
| Phases | 200 requests with headers and full-body timings |
| Payloads | 200 calls each with 1, 32 and 512 KiB prompts or 256 KiB of completion text |
| Startup | Configured container creation through first HTTP 200, then a 50-call warm-up curve |
| Sustained | Eight client threads for ten seconds, with Docker CPU and memory sampling |
| Sweep | Up to eight load processes with 1, 4, 16, 64 and 256 workers, at least 20 calls per worker |
| Warm concurrency | Eight load processes, each with 1, 8 or 32 threads, for 8, 64 or 256 total clients. Three warm-ups per client and ten seconds per level. |

The [stand-in](upstream.py) returns a fixed OpenAI-compatible completion over HTTP. Both sides use TCP_NODELAY. The client reads the entire body and checks status on timed calls. Separate probes verify the expected answer and size. Latencies use the median and nearest-rank percentiles. The sweep includes worker startup, TCP setup and teardown. Workers start as they become ready. Use the [synchronized burst probe](#diagnose-connection-bursts) to start all connections together. A connection retry or failure is recorded and prevents a clean validation.

### How the warm run differs

With `--warm-only`, each thread opens a persistent HTTP/1.1 connection to its target and
performs three successful calls. A shared barrier starts the clock once every client is
ready. Each client sends another request as soon as it has checked the previous reply.
New requests stop at ten seconds. Wall time includes the last outstanding responses and
excludes process startup and teardown. Every client must complete at least one timed call.
An HTTP error, closed connection, malformed completion or answer other than `ok` stops
the run. The warm runner never retries a request.

Latency includes sending the request and reading the complete body. JSON verification
occurs after that timer and before the next request. It contributes to the throughput
cost. The number of upstream sockets is up to each gateway. This closed-loop workload
does not measure queue growth under a fixed incoming request rate. The standard eight-thread
pass also samples resources, so its rps can differ from the eight-client warm pass.

The terminal summary’s `rps@16` (or `rps@8` on edge) comes from the short sweep.
The report’s sustained eight-client rate comes from `sustained.throughput_rps`
in the JSON, measured during the resource sampling window.

The idle memory result is the largest of three samples. Loaded memory is the highest sampled value. CPU milliseconds per request equal the mean Docker CPU percentage divided by 100, multiplied by elapsed milliseconds and divided by successful requests. Gateway resource figures exclude upstream and load generator costs.

## Configuration differences

KalGateway provisions a provider key, model and caller key on a persistent volume before the timed restart. LiteLLM reads [its configuration](gateways/litellm.yaml). Portkey uses per-request headers. Bifrost uses a [custom provider and virtual key](gateways/bifrost.json) with its own log storage. No attempt was made to equalize all background services. All credentials in the fixtures are synthetic.

The default KalGateway image uses the balanced profile, a local file database and
in-memory usage batching. Successful access logs are sampled once per 100 requests.
The benchmark configures a direct model without a cache, spending limits, guardrails or
provider slot caps. Scope and Watch are off except in the dedicated monitored edge pass.
The other products use their listed fixture settings and defaults. The comparison
measures these deployments and excludes real inference, TLS and external plugins.

Treat unusually fast or slow results as reasons to repeat a test. One target runs at a time on a shared host. The Python upstream uses a thread per connection. Scheduling, connection churn and load generation can dominate a short sweep. See [why speed matters](../Concepts/17-why-speed-matters.md) for production measurements.

## Check the evidence

```sh
python3 -m unittest discover -s benchmarks -p 'test_*.py'
python3 benchmarks/validate.py benchmarks/*.json
python3 benchmarks/report.py --check
python3 benchmarks/concurrency_report.py --check
```

The tests use loopback and the Python standard library. The offline validator checks
recorded aggregates. Individual request traces cannot be reconstructed from them.
To refresh the comparison, put the four validated Docker records in this directory
as `results.json`, `warm.json`, `edge-control.json` and `edge-watch.json`. Run the
[burst probes](#diagnose-connection-bursts) with the same KalGateway image and
copy `host.json`, `host-competition.json` and `internal.json` to `benchmarks/burst/`. Run
`python3 benchmarks/report.py` to check the image IDs and refresh the README
and detailed report. The four comparison passes must also match on
host, build inputs and request. Update the interpretation after reviewing the data.

The [native tables](../benchmarks_results.md#native-regression-checks) are generated
separately with `python3 benchmarks/concurrency_report.py`. Replace all three records
in `benchmarks/concurrency/` together so their executable hashes agree.

## Native regression checks

Build the gateway and local stand-in for a single-build check. This test needs
neither Docker nor provider credentials.

```sh
mkdir -p target/perf
cargo build --release --locked -p kalgateway-server --bin kalgateway --example concurrency
python3 benchmarks/concurrency.py --candidate target/release/kalgateway \
  --levels 8 --seconds 3 --repeats 1 --output target/perf/smoke.json
```

The full default sweep uses 1, 8, 16, 32, 64, 128, 256, 512 and 1,024 clients, five
alternating pairs and 30 seconds per sample. Pass `--levels 1 8 64 256 --seconds 3 --repeats 3`
for a short check. Choose workloads with `--workloads large budget limits journal guardrail`.
See the [streaming fixture](#streaming-and-buffered-control) for timed content. Large client counts
need enough file descriptors for both sides of the proxy and sufficient free ephemeral
ports. Add `--cooldown 3` or increase the interval on a host with many sockets in TIME_WAIT.

For a paired test, add `--baseline` with the path to a saved binary. Use `--tuning` for a JSON
object of candidate proxy settings. A warm-up failure, invalid body, HTTP error, overload
refusal or reported usage or access-log loss invalidates the run. The runner checkpoints
after each sample and marks the report complete only after all quality checks pass.
With `--strict`, any paired throughput decline or latency, CPU, memory or startup increase
greater than 5% exits unsuccessfully. Preserve the raw data for review.

The native tests use one HTTP/1.1 client per worker. Each verifies three warm-up calls,
then every client begins timed work together. The timer includes outstanding calls at the
end. Success requires HTTP 200 and the exact expected response. CPU estimates include
warm-ups, and process RSS samples are spaced about 200 ms apart. The reference
executable is identified by SHA-256 in the raw data. It is not bundled in the
source tree. For a new comparison, put your reference at `target/perf/baseline`.
Use the same pair of binaries for all three workloads.

Set `--shared-tuning` to give both builds identical provider limits. Omitting both
tuning flags uses the default settings. The native fixture uses the credential name
`loop`. For the unqueued check use
`--levels 256 --seconds 5 --repeats 3`. For the budget workload use
`--workloads budget --levels 8 --seconds 5 --repeats 5`.

```sh
python3 benchmarks/concurrency.py --baseline target/perf/baseline \
  --candidate target/release/kalgateway --levels 256 --seconds 4 --repeats 3 \
  --shared-tuning '{"upstreams":{"loop":{"min":16,"initial":16,"max":16,"target_ms":1000,"max_queue":256,"queue_ms":3000}}}' \
  --output target/queued.json
```

For in-process profiling, use `cargo bench --workspace --locked`. To measure the
cost of reserving and settling an agent and team budget on one local database,
run the [spending benchmark](../crates/kalgateway-server/benches/request_path.rs).

```sh
cargo bench --locked -p kalgateway-server --bench request_path -- spending/ --warm-up-time 2 --measurement-time 5 --sample-size 50
```

## Diagnose connection bursts

[The burst probe](burst.py) starts eight load processes before timing. A barrier
releases 256 clients to open connections together. Each sends 20 consecutive requests
and verifies every completion. Throughput includes TCP setup through the last full
response. The latency distributions separate TCP connect, first response after
connect and the remaining 19 requests. The client never retries. An HTTP failure,
connection closure, unexpected completion, overload or usage loss fails the test.

Each repetition starts a fresh gateway and makes one readiness call. The optional
ten-second warm pass follows the last burst. The probe waits outside the timed
interval for KalGateway to persist the expected usage count, including warm-ups.
Add `--bifrost` to run that target with the same fixture.

```sh
# Reuse kalgateway:bench from the comparison above
mkdir -p target
docker build --target build -t kalgateway:burst-builder .
docker build -f benchmarks/Dockerfile.burst -t kalgateway:burst-upstream benchmarks

# First host run with the Python upstream through published loopback ports
python3 benchmarks/burst.py --image kalgateway:bench --warm --repeats 5 --out target/host.json

# Rust upstream and load generator on the same Docker network
python3 benchmarks/burst.py --image kalgateway:bench --internal --warm \
  --rust-image kalgateway:burst-upstream --queue-wait-ms 250 \
  --tuning '{"listen_backlog":1024,"provider_pools":{"bench-upstream":{"max_connecting":8,"max_idle":64}},"upstreams":{"bench-upstream":{"min":32,"initial":32,"max":32,"target_ms":1000,"max_queue":256,"queue_ms":3000}}}' \
  --out target/internal.json

# Repeat the first host run and include Bifrost
python3 benchmarks/burst.py --image kalgateway:bench --warm --repeats 5 --bifrost \
  --out target/host-competition.json
```

The Rust fixture uses the Python fixture’s exact completion bytes. It supports
only the fixed-size probe. To isolate networking, repeat the same command with
and without `--internal`, keeping all other settings constant. An internal client
shares Docker CPU time and bypasses host port forwarding. These results are
separate from the [published sweep](../benchmarks_results.md#short-concurrency-sweep),
which includes load process creation and teardown.

## Streaming and buffered control

Save the release binary built from tag v0.1.0 as `target/perf/baseline`.
Use the same Rust toolchain, console bundle and machine for both builds.
The fixture is local and uses no provider keys. Run each command separately
on an idle host. The client sends three warm-ups per connection before the
timed interval and drains outstanding requests at the end.

```bash
mkdir -p target/perf
cargo build --release --locked -p kalgateway-server --bin kalgateway --example concurrency
python3 benchmarks/concurrency.py --candidate target/release/kalgateway \
  --workloads stream --direct --levels 8 64 256 --seconds 5 --repeats 3 \
  --chunks 32 --first-chunk-ms 40 --chunk-delay-ms 10 --output target/perf/ttft.json
python3 benchmarks/concurrency.py --baseline target/perf/baseline --candidate target/release/kalgateway \
  --levels 8 64 256 --seconds 4 --repeats 3 --output target/perf/buffered.json
python3 benchmarks/startup.py --baseline target/perf/baseline --candidate target/release/kalgateway \
  --output target/perf/startup.json
python3 benchmarks/streaming_report.py --check
```

The last command verifies the checked-in [results](../benchmarks_results.md#streaming-time-to-first-content).
To publish a replacement, review all three local files, copy them together to
`benchmarks/streaming/`, run `python3 benchmarks/streaming_report.py` and update the
hardware and interpretation. Rows with incomplete streams, refusals or lost events
fail validation. TTFT excludes empty deltas and heartbeats. Completion requires the
expected number of chunks, usage, the done marker and EOF.
