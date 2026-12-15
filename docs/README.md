# KalGateway docs

Start with the [quickstart](quickstart.md) for a local model call or the
[edge deployment](edge.md) for a persistent single-node installation.

| Page | What it covers |
|---|---|
| [Self-hosting and edge](edge.md) | One container, local inference, safe network defaults, backup and verification |
| [Gateway policies](policies.md) | Upgrade to schema 6, control roles, explicit grants, shared limits, durability, retention and routing |
| [Quickstart](quickstart.md) | Build, run, create a model, make a call |
| [Configuration](configuration.md) | Bootstrap file, environment variables, connection pools, provider queues and usage delivery |
| [Control API](control-api.md) | Every endpoint on the control listener, with request and response shapes |
| [Resources](resources.md) | The spec of every resource kind, with defaults and limits |
| [Integration](integration.md) | SDK examples, MCP and A2A clients, deployment checklist |
| [Extending](extending.md) | Add a provider adapter, a resource kind, a routing strategy, a guardrail, a gateway surface |
| [MCP and A2A gateways](gateways.md) | The MCP and A2A relays: routes, access lists, the tool allowlist, agent cards, telemetry |
| [Guardrail plugins](plugins.md) | The four guardrail engines that run outside the gateway, and how a guardrail uses them |
| [Provider compatibility](provider-compatibility.md) | Routing, authentication, request examples and transport restrictions |
| [Spending budgets](budgets.md) | Attach caller keys to device, user, agent and team allowances |
| [Proxy](proxy.md) | The client-facing endpoints, routing, limits, guardrails, cache, error shapes |
| [Observability](observability.md) | Metrics, spans and OpenTelemetry export |
| [AI Gateway Scope and Watch](scope-and-watch.md) | Built-in MCP monitoring, rolling trends, local alerts and optional BYOK explanations |
| [Console](console.md) | The web console: build it, serve it, sign in |
| [Operations](operations.md) | Hot reload, the store, the master key, backups, several gateways |
| [Deployment tests](deployment-tests.md) | Docker smoke tests, edge persistence and multi-node acceptance checks |
| [Benchmark results](../benchmarks_results.md) | Gateway comparison, reconnect bursts, edge memory and regressions |
| [Benchmark guide](../benchmarks/README.md) | Reproduce a workload, validate raw data and refresh the tables |
| [Architecture](architecture.md) | The crates and the path a request takes |

The repository README is the short version; these pages are the reference. The pages in
[Concepts/](../Concepts/README.md) answer the questions behind the design — what an AI gateway is,
why Rust, what the benchmarks measured, and how the gateway is meant to grow.
