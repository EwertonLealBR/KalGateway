# [KalGateway](https://www.kalmantic.com/kalgateway)

**KalGateway by [Kalmantic](https://www.kalmantic.com)**, an applied AI lab.

KalGateway is an open-source (MIT), self-run AI gateway for LLM, MCP and A2A traffic,
written in Rust with an embedded Turso database. Put your applications and agents
behind one endpoint for routing, fallback, rate limits, budgets, usage tracking and
access policies across model providers, MCP servers and A2A agents. Product page:
https://www.kalmantic.com/kalgateway

Run local models and cloud providers behind one self-hosted AI gateway. KalGateway
ships as a Rust binary with an embedded console. Run it on an edge device with a local
database or connect multiple gateways to a shared libSQL primary.

[Quickstart](docs/quickstart.md) · [Edge deployment](docs/edge.md) · [Use cases](Concepts/16-use-cases.md) · [Documentation](docs/README.md) · [Benchmarks](benchmarks_results.md)

## Run locally with Docker

On macOS or Linux with Docker running, Bash, curl and OpenSSL installed, run
the [launcher](scripts/start.sh) from any directory.

```bash
curl -fsSL https://raw.githubusercontent.com/Kalmantic/KalGateway/main/scripts/start.sh | bash
```

The first run builds from GitHub and can take several minutes. Open the
[console](http://127.0.0.1:8001/console/) and use the token retrieval command
printed in your terminal. The API listens at `http://127.0.0.1:8080/v1`.
See the [Docker quickstart](docs/quickstart.md#one-command-docker-start) to
connect a model, back up credentials or change ports.

## Choose a deployment

| Where you run it | Start here |
|---|---|
| Standalone binary | [Installation and rollback](docs/binaries.md) · [Release assets](https://github.com/Kalmantic/KalGateway/releases) |
| Developer workstation | [Build from source and send your first request](docs/quickstart.md) |
| Home server, factory or IoT site | [Start the single-node Docker stack](docs/edge.md#first-start) |
| Shared service | [Run two gateways behind TLS](docs/deployment-tests.md#the-compose-file-as-a-deployment) |

Use a separate caller key for each device, user or agent. Keep provider credentials
and the master key on the gateway. The [console](docs/console.md) runs on the private
control listener at `http://127.0.0.1:8001/console` by default.

## What you can control

- **Model access.** Connect [OpenAI, Anthropic, Gemini, Vertex AI, Bedrock, Azure OpenAI
  and Ollama](docs/provider-compatibility.md). Give clients stable model names and
  restrict [MCP tools and A2A agents](docs/gateways.md) per key.
- **Traffic.** Choose from [six routing strategies](docs/policies.md#routing-strategies),
  isolate [connection pools](docs/configuration.md#absorb-a-burst-of-connections)
  and [bound the queue](docs/configuration.md#protect-a-slow-upstream) for a slow provider.
  Enable [response caching](Concepts/07-response-caching.md) for repeatable calls.
- **Spending and data.** Combine request and token limits with
  [device, user, agent and team budgets](docs/budgets.md). Apply content rules and
  [guardrail plugins](docs/plugins.md) before sending data to a model.
- **Operations.** [AI Gateway Scope and Watch](docs/scope-and-watch.md) expose rolling
  trends through read-only MCP tools and flag sustained changes. Optionally supply
  a model key for incident explanations. Humans set policy and approve changes.
  [Agent-managed operations](Concepts/19-agent-managed-gateways.md) describes the roadmap.

## Performance

We compared four gateways and a direct synthetic upstream on the same Apple M5 Pro
workstation using Docker. **Bold** marks the best gateway result in each row. The
direct path is a reference. These timings exclude model inference and TLS.

<!-- comparison:start -->
| Metric | KalGateway | LiteLLM | Portkey | Bifrost | Upstream alone |
|---|---:|---:|---:|---:|---:|
| Median latency | **0.173 ms** | 6.312 ms | 0.785 ms | 0.425 ms | 0.125 ms |
| p95 latency | **0.251 ms** | 7.687 ms | 1.744 ms | 0.891 ms | 0.181 ms |
| p99 latency | **0.321 ms** | 8.510 ms | 2.722 ms | 1.253 ms | 0.195 ms |
| Cold start | **0.179 s** | 7.867 s | 0.577 s | 0.558 s | — |
| Memory at rest | **4.2 MiB** | 826.9 MiB | 75.7 MiB | 359.1 MiB | — |
| Sampled peak under load | **15.0 MiB** | 856.9 MiB | 162.5 MiB | 1,265.7 MiB | 15.8 MiB |
| CPU per request | **0.052 ms** | 5.933 ms | 0.271 ms | 0.537 ms | 0.057 ms |
| Sustained, 8 connections | **14,274 rps** | 144 rps | 3,548 rps | 6,542 rps | 13,950 rps |
| 256 KiB response, median | **0.472 ms** | 7.404 ms | 2.422 ms | 1.494 ms | 0.378 ms |
| 64 warm connections, 10 s | **16,483 rps** | 193 rps | 3,193 rps | 11,064 rps | 17,781 rps |
| 64 warm connections, p99 | **15.109 ms** | 381.284 ms | 31.982 ms | 21.544 ms | 13.975 ms |
| 256 warm connections, 10 s | **15,937 rps** | 196 rps | 2,980 rps | 9,939 rps | 18,054 rps |
| 256 warm connections, p99 | **64.999 ms** | 1,504.180 ms | 134.417 ms | 215.388 ms | 57.958 ms |
| 64 new connections, burst p99 | 69.558 ms | 612.128 ms | 127.135 ms | **57.143 ms** | 47.847 ms |
| 256 new connections, burst rate | **15,488 rps** | 176 rps | 3,070 rps | 4,731 rps | 17,129 rps |
<!-- comparison:end -->

KalGateway led warm throughput at 8, 64 and 256 clients. At 256 clients it served
**15,937 requests/s**, with a 65 ms p99. The short sweep also includes worker
startup and TCP setup. Bifrost had a lower p99 and higher throughput at 64 new
connections. KalGateway led throughput at 256 new connections.

When 256 clients connected simultaneously in five repeated bursts, KalGateway
had a higher median rate than Bifrost (15,548 vs. 8,269 requests/s). **Bifrost
had the shorter worst-case wait** at 460 ms, compared with 1,006 ms for KalGateway.

In a separate [test against an earlier KalGateway build](benchmarks_results.md#native-regression-checks),
256 callers sharing 16 provider slots saw 24.5% higher throughput and 77.4% lower
p99. Median latency rose 14.4%. Without a provider cap, throughput fell 3.2%
and p99 rose 5.8%.

[Streaming time to first content](benchmarks_results.md#streaming-time-to-first-content) · [Detailed results and limitations](benchmarks_results.md) · [Synchronized bursts](benchmarks_results.md#burst-and-queue-follow-up) · [Reproduce the measurements](benchmarks/README.md)

## Contributing

[Contributor guide](CONTRIBUTING.md) · [Report a bug](.github/ISSUE_TEMPLATE/bug.md) ·
[Suggest a feature](.github/ISSUE_TEMPLATE/feature.md) · [Pull request checklist](.github/pull_request_template.md) ·
[Report a vulnerability privately](https://github.com/Kalmantic/KalGateway/security/advisories/new)

## License

[MIT](LICENSE)
