# 13. How to read the benchmarks

## How much time does a gateway add?

The [comparison](../benchmarks_results.md) sends the same chat request through four gateways and directly to a fast stand-in. All five paths include the client, Docker networking and an HTTP response. The direct path is a reference point. Because targets run in sequence, subtracting two medians can give a misleading estimate of gateway overhead. Use the [warm concurrency results](../benchmarks_results.md#warm-concurrency) to compare tail latency and throughput within the same time window.

Read p99 alongside the median. With 500 calls, about five calls occupy the slowest 1%. A short test is sensitive to scheduling and contention. For capacity planning, repeat a sustained run at your intended concurrency and measure latency and failures during that same window. The published sequential p99 and eight-connection throughput are separate experiments.

## Which test models a reconnect storm?

The [short sweep](../benchmarks_results.md#short-concurrency-sweep) includes the cost of starting and stopping load workers. The [synchronized burst](../benchmarks_results.md#burst-and-queue-follow-up) starts the workers first, then releases all clients together. Its raw records separate TCP setup, the first response and the next 19 responses. A slow connection setup calls for different tuning than a long wait for a provider slot.

## Why do the Rust numbers look much smaller?

The [request benchmarks](../crates/kalgateway-server/benches/request_path.rs) call the proxy router in-process. They include a loopback upstream and skip the client socket into the gateway. The [native load test](../benchmarks_results.md#native-regression-checks) uses a client socket, separate processes and a synthetic HTTP server outside Docker. Compare results within each method.

These tests are useful for catching regressions in a code path. A cache lookup benchmark excludes key construction, authentication, transport and serialization. A fast streaming fixture tells you little about a long-running generation on a real network.

## How should I evaluate an edge node?

1. Run the [container harness](../benchmarks/README.md) with `--edge` to check a constrained gateway.
2. Replace the synthetic model in your application test with the intended local or remote service. Include TLS, guardrails and representative payloads.
3. Measure first useful token, final answer, dropped usage, overload responses, memory, power and recovery time. Include a burst after a network outage.
4. Repeat on the intended device under sustained load. A CPU quota on a workstation cannot reproduce thermal throttling or storage latency on that device.

Next, read [how KalGateway can grow](14-expandability.md).
