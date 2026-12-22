# KalGateway benchmark results

## Performance relative to LiteLLM

**LiteLLM = 1×.** A higher multiplier is better. The measured value appears
in parentheses below each multiplier. Bold marks the best result in each row.

<!-- relative:start -->
| Metric | KalGateway | Bifrost | Portkey | LiteLLM |
|---|---:|---:|---:|---:|
| **Response speed** | | | | |
| Median latency | **36.5×**<br>(0.173 ms) | 14.9×<br>(0.425 ms) | 8.0×<br>(0.785 ms) | 1×<br>(6.312 ms) |
| p95 latency | **30.6×**<br>(0.251 ms) | 8.6×<br>(0.891 ms) | 4.4×<br>(1.744 ms) | 1×<br>(7.687 ms) |
| p99 latency | **26.5×**<br>(0.321 ms) | 6.8×<br>(1.253 ms) | 3.1×<br>(2.722 ms) | 1×<br>(8.510 ms) |
| Cold start | **43.9×**<br>(0.179 s) | 14.1×<br>(0.558 s) | 13.6×<br>(0.577 s) | 1×<br>(7.867 s) |
| 256 KiB response | **15.7×**<br>(0.472 ms) | 5.0×<br>(1.494 ms) | 3.1×<br>(2.422 ms) | 1×<br>(7.404 ms) |
| **Sustained throughput** | | | | |
| 8 clients | **107.0×**<br>(16,678.8 rps) | 48.9×<br>(7,628.6 rps) | 21.2×<br>(3,297.3 rps) | 1×<br>(155.9 rps) |
| 64 clients | **85.3×**<br>(16,483.0 rps) | 57.2×<br>(11,064.4 rps) | 16.5×<br>(3,192.9 rps) | 1×<br>(193.3 rps) |
| 256 clients | **81.5×**<br>(15,937.1 rps) | 50.8×<br>(9,939.3 rps) | 15.2×<br>(2,979.5 rps) | 1×<br>(195.5 rps) |
| **Tail latency under load (p99)** | | | | |
| 8 clients | **62.3×**<br>(1.282 ms) | 19.2×<br>(4.158 ms) | 13.1×<br>(6.097 ms) | 1×<br>(79.840 ms) |
| 64 clients | **25.2×**<br>(15.109 ms) | 17.7×<br>(21.544 ms) | 11.9×<br>(31.982 ms) | 1×<br>(381.284 ms) |
| 256 clients | **23.1×**<br>(64.999 ms) | 7.0×<br>(215.388 ms) | 11.2×<br>(134.417 ms) | 1×<br>(1,504.180 ms) |
| **Resource efficiency** | | | | |
| Idle memory | **196.9×**<br>(4.2 MiB) | 2.3×<br>(359.1 MiB) | 10.9×<br>(75.7 MiB) | 1×<br>(826.9 MiB) |
| Loaded memory | **57.1×**<br>(15.0 MiB) | 0.68×<br>(1,265.7 MiB) | 5.3×<br>(162.5 MiB) | 1×<br>(856.9 MiB) |
| CPU per request | **114.1×**<br>(0.052 ms) | 11.0×<br>(0.537 ms) | 21.9×<br>(0.271 ms) | 1×<br>(5.933 ms) |
| **Burst throughput** | | | | |
| 64 connections | 54.0×<br>(8,941.0 rps) | **57.2×**<br>(9,472.3 rps) | 20.5×<br>(3,389.5 rps) | 1×<br>(165.5 rps) |
| 256 connections | **88.1×**<br>(15,488.3 rps) | 26.9×<br>(4,731.2 rps) | 17.5×<br>(3,069.6 rps) | 1×<br>(175.8 rps) |
<!-- relative:end -->

Throughput ratios divide each gateway’s request rate by LiteLLM’s. For latency,
startup, memory and CPU, the ratio is reversed. For example, 36.5× on median
latency means LiteLLM took 36.5 times as long as KalGateway.

Sustained throughput and p99 under load use the [warm runs](#warm-concurrency).
Loaded memory is the sampled peak during the separate eight-client CPU test.
Burst throughput uses the [short sweep](#short-concurrency-sweep), which includes
worker startup. See [synchronized bursts](#burst-and-queue-follow-up) for reconnect delays.

On 15 December 2026, KalGateway, LiteLLM, Portkey and Bifrost ran one at a time
against the same synthetic chat completion on an Apple M5 Pro workstation
(18 cores, arm64, macOS 27.2.1, Docker 29.8.2). The direct upstream ran separately.
Every target used local HTTP. These timings include container networking and
exclude model inference, external guardrail engines and TLS.

[Headline comparison](README.md#performance) · [Reproduction guide](benchmarks/README.md) · [Standard data](benchmarks/results.json) · [Warm data](benchmarks/warm.json)

For a long-running service, start with [warm concurrency](#warm-concurrency).
For devices recovering from a network outage, see [connection bursts](#burst-and-queue-follow-up).
For the cost of limiting a shared model, see [native regression checks](#native-regression-checks).

## Sequential latency and resources

<!-- sequential:start -->
| Metric | KalGateway | LiteLLM | Portkey | Bifrost | Upstream alone |
|---|---:|---:|---:|---:|---:|
| Sequential median | **0.173 ms** | 6.312 ms | 0.785 ms | 0.425 ms | 0.125 ms |
| Sequential p95 | **0.251 ms** | 7.687 ms | 1.744 ms | 0.891 ms | 0.181 ms |
| Sequential p99 | **0.321 ms** | 8.510 ms | 2.722 ms | 1.253 ms | 0.195 ms |
| Slowest of 500 | **1.210 ms** | 9.662 ms | 5.137 ms | 3.195 ms | 0.230 ms |
| Cold start | **0.179 s** | 7.867 s | 0.577 s | 0.558 s | — |
| Memory at rest | **4.2 MiB** | 826.9 MiB | 75.7 MiB | 359.1 MiB | — |
| Sampled peak at 8 clients | **15.0 MiB** | 856.9 MiB | 162.5 MiB | 1,265.7 MiB | 15.8 MiB |
| CPU per request | **0.052 ms** | 5.933 ms | 0.271 ms | 0.537 ms | 0.057 ms |
| Throughput at 8 clients | **14,274 rps** | 144 rps | 3,548 rps | 6,542 rps | 13,950 rps |
<!-- sequential:end -->

KalGateway had the lowest median, p95 and p99 on the 500-call sequential pass.
It also used the least idle memory and CPU per request. With eight clients it
served 142,788 requests in about ten seconds, 2.18 times Bifrost’s rate. This
throughput pass is separate from the sequential test. Bold marks the best gateway
in each row. The direct upstream is a reference.

## Warm concurrency

Each client established its connection and checked three responses before the
shared clock started. Eight load processes kept the specified number of clients
busy for ten seconds per level. Each timed response had to return HTTP 200 and
the expected completion. The rate includes the time for outstanding calls to
finish. Within each level, latency and throughput describe the same requests.

<!-- warm:start -->
| Metric | KalGateway | LiteLLM | Portkey | Bifrost | Upstream alone |
|---|---:|---:|---:|---:|---:|
| 8 clients, throughput | **16,679 rps** | 156 rps | 3,297 rps | 7,629 rps | 18,665 rps |
| 8 clients, median | **0.425 ms** | 49.909 ms | 2.064 ms | 0.901 ms | 0.374 ms |
| 8 clients, p95 | **0.858 ms** | 64.881 ms | 4.064 ms | 1.778 ms | 0.816 ms |
| 8 clients, p99 | **1.282 ms** | 79.840 ms | 6.097 ms | 4.158 ms | 1.126 ms |
| 64 clients, throughput | **16,483 rps** | 193 rps | 3,193 rps | 11,064 rps | 17,781 rps |
| 64 clients, median | **3.005 ms** | 327.358 ms | 19.223 ms | 4.272 ms | 2.738 ms |
| 64 clients, p95 | **10.241 ms** | 360.667 ms | 26.687 ms | 13.041 ms | 9.515 ms |
| 64 clients, p99 | **15.109 ms** | 381.284 ms | 31.982 ms | 21.544 ms | 13.975 ms |
| 256 clients, throughput | **15,937 rps** | 196 rps | 2,980 rps | 9,939 rps | 18,054 rps |
| 256 clients, median | **10.826 ms** | 1,298.856 ms | 80.880 ms | 17.248 ms | 10.242 ms |
| 256 clients, p95 | **43.849 ms** | 1,483.954 ms | 108.344 ms | 65.444 ms | 39.497 ms |
| 256 clients, p99 | **64.999 ms** | 1,504.180 ms | 134.417 ms | 215.388 ms | 57.958 ms |
<!-- warm:end -->

At 256 warm connections, KalGateway served 60% more requests per second than
Bifrost, the next fastest gateway. Moving from 64 to 256 clients raised
KalGateway’s p99 from 15.109 ms to 64.999 ms while throughput fell by 3.3%.
For a service with a 50 ms p99 target, the extra concurrency would miss the
target without increasing throughput.

The warm test uses more load processes than the eight-thread resource test.
The Python stand-in uses one thread per connection. Client scheduling, network
queues and upstream capacity can limit all five paths. A higher rate than the
direct run cannot establish a negative gateway overhead.

## Short concurrency sweep

<!-- sweep:start -->
| Metric | KalGateway | LiteLLM | Portkey | Bifrost | Upstream alone |
|---|---:|---:|---:|---:|---:|
| 1 connection | **5,068 rps** | 142 rps | 1,878 rps | 2,364 rps | 5,451 rps |
| 1 connection, p99 | **0.464 ms** | 11.884 ms | 1.721 ms | 0.943 ms | 0.478 ms |
| 4 connections | **12,334 rps** | 149 rps | 3,904 rps | 5,671 rps | 19,830 rps |
| 4 connections, p99 | **0.634 ms** | 37.495 ms | 2.670 ms | 4.046 ms | 0.377 ms |
| 16 connections | **14,509 rps** | 151 rps | 3,573 rps | 9,140 rps | 18,508 rps |
| 16 connections, p99 | **2.962 ms** | 138.624 ms | 10.715 ms | 5.817 ms | 2.533 ms |
| 64 connections | 8,941 rps | 166 rps | 3,390 rps | **9,472 rps** | 17,338 rps |
| 64 connections, p99 | 69.558 ms | 612.128 ms | 127.135 ms | **57.143 ms** | 47.847 ms |
| 256 connections | **15,488 rps** | 176 rps | 3,070 rps | 4,731 rps | 17,129 rps |
| 256 connections, p99 | **221.144 ms** | 7,487.616 ms | 1,236.927 ms | 226.262 ms | 206.710 ms |
<!-- sweep:end -->

This sweep includes starting and stopping load workers and opening TCP connections.
Workers begin as soon as they are ready. At 64 clients Bifrost had a lower p99
(57.143 ms against 69.558 ms) and higher throughput. At 256 clients KalGateway
had the highest gateway throughput, but its p99 still reached 221.144 ms. The
direct path reached 206.710 ms. For a coordinated reconnect, use the
[synchronized burst](#burst-and-queue-follow-up) below.

## Startup and connections

<!-- startup:start -->
| Metric | KalGateway | LiteLLM | Portkey | Bifrost | Upstream alone |
|---|---:|---:|---:|---:|---:|
| First successful call | **1.640 ms** | 107.973 ms | 19.943 ms | 2.254 ms | — |
| Next call | **0.830 ms** | 8.901 ms | 3.291 ms | 1.317 ms | — |
| Tenth warm-up call | **0.257 ms** | 6.704 ms | 3.143 ms | 0.439 ms | — |
| Last 10 warm-ups, median | **0.221 ms** | 8.122 ms | 0.966 ms | 0.356 ms | — |
| New connection, median | **0.319 ms** | 6.956 ms | 0.817 ms | 0.567 ms | 0.297 ms |
| Headers, median | **0.166 ms** | 6.492 ms | 0.575 ms | 0.404 ms | 0.122 ms |
| Body complete, median | **0.168 ms** | 6.546 ms | 0.577 ms | 0.405 ms | 0.123 ms |
| p99 / median | 1.85× | **1.35×** | 3.46× | 2.95× | 1.56× |
<!-- startup:end -->

Cold start measures container creation from an existing image through the first
successful call, with configuration already in place. It is one observation.
The first-call row measures only that request. Header and complete-body timings
come from a separate 200-call pass. They do not measure time to first generated token.

## Payload sensitivity

<!-- payloads:start -->
| Metric | KalGateway | LiteLLM | Portkey | Bifrost | Upstream alone |
|---|---:|---:|---:|---:|---:|
| 1 KiB prompt, median | **0.164 ms** | 6.482 ms | 0.642 ms | 0.413 ms | 0.121 ms |
| 1 KiB prompt, p99 | **0.189 ms** | 8.429 ms | 2.481 ms | 1.855 ms | 0.137 ms |
| 32 KiB prompt, median | **0.186 ms** | 6.665 ms | 0.865 ms | 0.701 ms | 0.136 ms |
| 32 KiB prompt, p99 | **0.248 ms** | 9.362 ms | 2.679 ms | 3.663 ms | 0.157 ms |
| 512 KiB prompt, median | **0.452 ms** | 8.035 ms | 2.922 ms | 2.449 ms | 0.237 ms |
| 512 KiB prompt, p99 | **0.545 ms** | 11.715 ms | 5.868 ms | 8.530 ms | 0.310 ms |
| 256 KiB response, median | **0.472 ms** | 7.404 ms | 2.422 ms | 1.494 ms | 0.378 ms |
| 256 KiB response, p99 | **0.627 ms** | 9.281 ms | 5.550 ms | 4.559 ms | 0.554 ms |
| Large response with JSON | 262,398 bytes | 262,427 bytes | 262,376 bytes | 262,789 bytes | 262,398 bytes |
<!-- payloads:end -->

The response probe verified 262,144 ASCII characters of completion text plus the
JSON envelope on each path. The other rows vary the input prompt while keeping
the completion small. Each latency sample contains 200 measured calls.

## Scope and Watch on one CPU

The same KalGateway image ran with one CPU, a 256 MiB limit, eight request slots
and a read-only root filesystem. The client and upstream were outside those limits.

<!-- edge:start -->
| Configuration | Median | p95 | p99 | Sustained at 8 | Idle memory | Sampled peak |
|---|---:|---:|---:|---:|---:|---:|
| [Both off](benchmarks/edge-control.json) | 0.154 ms | 0.267 ms | 0.694 ms | 10,213 rps | 2.9 MiB | 7.6 MiB |
| [Scope and Watch on](benchmarks/edge-watch.json) | 0.161 ms | 0.330 ms | 1.197 ms | 10,568 rps | 3.2 MiB | 7.7 MiB |
<!-- edge:end -->

Both runs stayed below 8 MiB of sampled gateway memory under load. With monitoring
enabled, idle memory increased by 0.3 MiB. Throughput was slightly higher, while
sequential p99 rose from 0.694 ms to 1.197 ms. Either shift could reflect run-to-run
variation.


The monitoring pass enables read-only Scope and local Watch rules. It excludes
paid explanations, active polling and full five-minute alert windows. One run per
configuration cannot isolate monitoring overhead. This workstation test does
not measure a physical IoT board, flash durability or model inference.

## Burst and queue follow-up

The [synchronized probe](benchmarks/README.md#diagnose-connection-bursts) opens 256
connections together and sends 20 requests per connection. Each burst starts with
a fresh gateway. The burst rate is the median across starts and the slowest request
is the maximum across all bursts. The warm pass runs for ten seconds on established
connections. Both host runs use the Python upstream through published loopback
ports. Host 2 repeats Host 1 with Bifrost added. The Docker network run uses
a Rust upstream and a load generator inside the private network.

<!-- bursts:start -->
| Path | Bursts | Burst rps | Slowest request | Warm rps | Warm p99 |
|---|---:|---:|---:|---:|---:|
| [Host 1](benchmarks/burst/host.json), direct | 5 | 16,451 | 329.392 ms | 18,094 | 57.555 ms |
| [Host 1](benchmarks/burst/host.json), KalGateway | 5 | 14,229 | 1,023.782 ms | 14,712 | 70.843 ms |
| [Host 2](benchmarks/burst/host-competition.json), direct | 5 | 16,341 | 334.053 ms | 17,634 | 58.431 ms |
| [Host 2](benchmarks/burst/host-competition.json), KalGateway | 5 | 15,548 | 1,005.708 ms | 15,128 | 68.964 ms |
| [Host 2](benchmarks/burst/host-competition.json), Bifrost | 5 | 8,269 | 460.178 ms | 10,818 | 210.949 ms |
| [Docker network](benchmarks/burst/internal.json), direct | 3 | 49,689 | 6.226 ms | 102,484 | 8.791 ms |
| [Docker network](benchmarks/burst/internal.json), KalGateway | 3 | 41,655 | 12.751 ms | 48,309 | 12.977 ms |

The next table gives the median of each burst’s p99. The first call starts after TCP setup. The other 19 calls reuse the connection. These percentiles describe different requests and cannot be added.

| Path | TCP connect p99 | First call p99 | Reused connection p99 |
|---|---:|---:|---:|
| Host 1, direct | 1.552 ms | 287.909 ms | 4.023 ms |
| Host 1, KalGateway | 3.424 ms | 304.955 ms | 173.036 ms |
| Host 2, direct | 1.904 ms | 291.631 ms | 3.882 ms |
| Host 2, KalGateway | 3.537 ms | 252.388 ms | 183.251 ms |
| Host 2, Bifrost | 2.757 ms | 243.058 ms | 209.350 ms |
| Docker network, direct | 2.603 ms | 3.480 ms | 3.058 ms |
| Docker network, KalGateway | 3.496 ms | 5.908 ms | 6.327 ms |
<!-- bursts:end -->

On Host 1, KalGateway’s median burst rate was 14,229 requests/s. Two of five
bursts fell below 5,000 requests/s. In those bursts the first call took over a
second at p99 even though every client connected in under 5 ms. The delay occurred
after the client connected. These timings cannot isolate the gateway, host
network and upstream contributions.

Host 2 reproduced the stall in one of five KalGateway bursts. KalGateway had
the higher median burst rate, but Bifrost kept every request below 500 ms.
Across both host runs, three of ten KalGateway bursts missed that threshold.
Warm p99 also exceeded 50 ms on both host runs, including the direct path.

Across the three internal bursts, 3,804 of 15,360 requests waited for a slot.
Mean wait among those calls was 0.369 ms. Mean time from admission to adapter
response was 0.322 ms across all calls. These intervals exclude client setup.

Both host runs used defaults. The internal run used 32 provider slots, eight
concurrent dials, a backlog of 1,024 and up to 250 ms of waiting for a full
usage queue. All three probes verified every response and waited for each
expected KalGateway usage event to reach the store.

An earlier trial against the fast Rust fixture dropped usage events when the
writer fell behind. We excluded that trial from the throughput figures. Waiting
for queue space can absorb a short burst, but the memory queue remains best-effort.
Use the [journal](docs/configuration.md#usage-batching) for crash recovery.

The two paths change the network, upstream and settings together. Their difference
cannot be attributed to a single optimization. Use the four-gateway comparison
above to compare default deployments.

## Native regression checks

The native runner compares this release with a reference binary built before the
queue changes. Both use the same settings, separate processes, warm loopback
connections and a local file database. The budget case reserves and settles an
agent and a team allowance on every call. The Docker tests use a different network
and load generator.

The starting build alternates between pairs. The tables show medians across runs.
Paired changes use the median of each matched release-to-reference ratio minus
one. This can differ from the ratio of the displayed medians. All latency values
are in milliseconds. The review column flags regressions above 5%.

<!-- paired:start -->
| Workload | Clients | Pairs × seconds | Reference rps | Release rps | Paired rps | Reference p99 | Release p99 | Paired p99 |
|---|---:|---:|---:|---:|---:|---:|---:|---:|
| [No provider cap](benchmarks/concurrency/default.json) | 256 | 3 × 5 | 42,674 | 41,448 | -3.2% | 7.721 | 8.142 | +5.8% |
| [16 provider slots](benchmarks/concurrency/queued.json) | 256 | 3 × 4 | 32,355 | 40,403 | +24.5% | 35.975 | 8.234 | -77.4% |
| [Agent and team budgets](benchmarks/concurrency/budget.json) | 8 | 5 × 5 | 1,726 | 1,716 | +1.0% | 8.780 | 8.135 | +6.4% |

Release latency in milliseconds, process CPU per call and sampled peak resident memory

| Workload | Clients | p50 | p95 | p99.9 | CPU µs/call | Paired CPU | Peak MiB | Review above 5% |
|---|---:|---:|---:|---:|---:|---:|---:|---|
| No provider cap | 256 | 6.022 | 7.503 | 9.897 | 91.7 | +0.7% | 44.9 | p99, startup |
| 16 provider slots | 256 | 6.248 | 7.627 | 8.767 | 99.9 | -67.8% | 32.4 | p50, startup |
| Agent and team budgets | 8 | 3.959 | 6.198 | 77.685 | 493.7 | -1.0% | 18.5 | p99, p99.9 |
<!-- paired:end -->

With 16 slots and 256 callers, FIFO admission reduced CPU per request by 67.8% and p99 by
77.4%. Median latency rose from 5.456 to 6.248 ms. Queued calls receive slots in
arrival order when the provider is full. With no queue, throughput fell 3.2% and p99 increased
5.8%. Startup also crossed the 5% review threshold in both chat workloads.

With agent and team budgets, paired throughput rose 1.0% while p99 increased
6.4% and p99.9 rose 72%. Individual p99.9 measurements ranged from 26 to 645 ms
on the reference and 32 to 664 ms on this release. No run reported dropped usage,
refusals or failed requests. This test does not establish unchanged tail latency.

## Builds and checks

<!-- builds:start -->
| Gateway | Version | Docker image ID (prefix) | Image size |
|---|---|---|---:|
| KalGateway | kalgateway 0.1.0 | `sha256:ada65fd51c05` | 150.0 MiB |
| LiteLLM | v1.115.0-dev.2 | `sha256:19f8eb4a5b8c` | 2,319.1 MiB |
| Portkey | 1.15.2 | `sha256:97f094d9c8a7` | 259.9 MiB |
| Bifrost | v2.9.1 | `sha256:f258ac001ad6` | 443.4 MiB |
<!-- builds:end -->

The full image IDs, build-input fingerprints, raw counts and timing parameters
are in the linked JSON records. The LiteLLM image is a development build. The
configurations differ in logging, authentication, telemetry and storage. KalGateway
uses a direct alias with local usage batching. It has no cache, budget, content
rules or provider slot cap in the cross-gateway test.

Six Docker samples per target informed CPU and loaded memory estimates. Sampling
can miss spikes. The standard run recorded zero failures, retries and reconnects.
KalGateway reported zero dropped usage events at the final status check. This
check takes place before shutdown, when some usage events can still be queued.

## Streaming time to first content

How long before a user sees text, and how long before the answer finishes?
The native client starts both clocks at dispatch. TTFT stops at the first nonempty
content delta, ignoring headers, heartbeats and role-only events. Total duration
includes usage, the completion marker and EOF. Times are in milliseconds.
Each percentile and rate is the median of the per-run values. Failure and drop
counts are sums. A direct request has no gateway usage writer.

<!-- streaming:start -->
Streaming · 3 pairs × 5 seconds per path

| Clients | Path | First p50 | p95 | p99 | Total p50 | p95 | p99 | rps | Failed | Usage drops |
|---:|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| 8 | KalGateway | 43.23 | 43.73 | 43.90 | 433.54 | 438.25 | 438.31 | 18.4 | 0 | 0 |
| 8 | Direct | 42.47 | 43.55 | 43.61 | 432.76 | 442.75 | 442.76 | 18.4 | 0 | — |
| 64 | KalGateway | 43.66 | 44.98 | 45.24 | 430.93 | 436.16 | 436.58 | 148.4 | 0 | 0 |
| 64 | Direct | 42.80 | 44.14 | 44.50 | 430.84 | 438.34 | 438.51 | 148.7 | 0 | — |
| 256 | KalGateway | 46.01 | 49.54 | 52.99 | 421.95 | 431.29 | 433.17 | 592.7 | 0 | 0 |
| 256 | Direct | 43.62 | 45.23 | 45.73 | 435.84 | 441.80 | 442.84 | 587.0 | 0 | — |

Buffered control · 3 pairs × 4 seconds per build

| Clients | v0.1.0 rps | Candidate rps | Paired rps | Paired p99 | Paired CPU | Regressions over 5% |
|---:|---:|---:|---:|---:|---:|---|
| 8 | 35,190 | 35,144 | -0.03% | -1.65% | +1.44% | — |
| 64 | 39,928 | 39,783 | -0.36% | +1.35% | +0.24% | — |
| 256 | 39,279 | 39,077 | -0.59% | -4.14% | +1.63% | startup +14.42% |

Startup follow-up · Median time to readiness was 11.89 ms for v0.1.0 and 12.01 ms for the candidate (+1.32% median paired change).
<!-- streaming:end -->

The [streaming fixture](benchmarks/streaming/ttft.json) emits 32 content events,
waiting 40 ms for the first and 10 ms between subsequent events. Scheduler delays
add to those minimums. The two paths ran separately on loopback on an 18-core Apple
M5 Pro running macOS 27.2.1, with three warm-ups per connection. These are synthetic
transport timings. They cannot predict a model's generation speed.

The [buffered control](benchmarks/streaming/buffered.json) compares the same Rust
candidate against v0.1.0. The measurements precede the console rebuild and version
bump. Executable hashes are in the data. The 256-client group flagged startup,
which occurs before clients connect. Its three paired startup differences were
smaller than the 5 ms polling interval. A [separate check](benchmarks/streaming/startup.json)
used 30 alternating pairs, new databases and 1 ms polling. The increase fell below
5%. Keep monitoring this on slower storage. [Reproduce the measurements](benchmarks/README.md#streaming-and-buffered-control).
