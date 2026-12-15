# Why speed matters

## When does a millisecond matter?

A single model call that takes two seconds rarely benefits much from saving a millisecond in the gateway. An agent may make many small calls to tools, embeddings, cached answers and local models. In a chain of 20 dependent calls, saving 2 ms on **each** hop saves 40 ms. For 20 parallel calls, the slowest dependency usually sets the wait. Adding up 20 median or p99 figures cannot predict the end-to-end percentile.

Measure the user-visible operation. For chat, time the first useful token and the final answer. For a tool loop, time the whole task including retries. For a device, count how often a decision arrives after its deadline.

## Why care about the tail?

After a network outage, devices often reconnect together. Averages hide how long the last few devices wait. Compare p95 and p99 at the expected burst size, then check failures, queueing and retries. At a steady 40 requests/s and 200 ms average residence time, about eight requests are active on average. Eight slots leave little room for variation. A slow stream occupies a slot until its body finishes or is dropped.

Spread retries and size capacity against the upstream. If several devices share one provider, a [bounded queue](../docs/configuration.md#protect-a-slow-upstream) gives callers a turn in arrival order. Keep the wait below the time left in the device’s deadline. Check [median and tail latency together](../benchmarks_results.md#native-regression-checks) because fair queueing can improve the slowest calls while increasing the typical wait. Raising the cap without spare memory or model capacity can increase tail latency.

## What does this mean for a small host?

CPU time per request helps estimate the work competing with inference. At 1,000 requests/s, 0.1 ms of CPU per request would consume roughly a tenth of one core. This example excludes the model and any external scanners. Memory at rest matters on an always-on box. Measure loaded memory too, especially with large responses and slow readers.

The [container comparison](../benchmarks_results.md) isolates a small HTTP exchange. Its headers measurement cannot tell you when a model emits a token. Repeat the test with your payloads, policies, network and actual hardware before choosing a device.

Next, read [how plugins work](18-plugin-architecture.md).
