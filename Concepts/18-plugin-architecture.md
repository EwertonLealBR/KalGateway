# How do plugins fit into KalGateway?

Built-in rules run inside the gateway. For checks that need another runtime, specialist models or a separate update cycle, a guardrail can call an HTTP service. The gateway contains adapters for LLM Guard, Llama Firewall, Microsoft Presidio and NVIDIA NeMo Guardrails. Operators run and configure the engines separately.

## How do I attach a scanner?

Create these resources in order through `POST /admin/v1/resources/{kind}`. The example assumes an existing provider key named `local`, a model called `support` on that provider and a trusted scanner on a private network. Use authenticated TLS across trust boundaries.

1. Create a `guardrail_plugin` to describe the service and its failure behavior.

```json
{"name":"scanner","spec":{"engine":"llm_guard","url":"http://scanner:8000","timeout_ms":750,"on_error":"block"}}
```

2. Create a `guardrail` that names it.

```json
{"name":"support-check","spec":{"mode":"block","plugins":["scanner"]}}
```

3. Attach the guardrail to a `model`.

```json
{"name":"support-chat","spec":{"provider_key":"local","upstream_model":"support","guardrails":["support-check"]}}
```

Wait for the active revision. Test allowed text, a known match, an unavailable scanner and a cached answer with synthetic data. Check every target of a failover route separately.

## What crosses the network?

For each guardrail, built-in rules run first. Each plugin then receives individual prose strings in sequence. A plugin can pass, rewrite or refuse a string. Input checks precede the model request. Buffered responses pass through output checks, including cache hits. A model with output rules or plugins refuses streaming requests. Treat the scanner as a processor of potentially sensitive content and review its logs and retention.

The timeout applies per engine call. Five strings sent to two plugins can mean ten calls in sequence. Measure the entire policy chain. On constrained hosts, start with local rules and add external checks where they provide measurable coverage.

## What happens if the engine fails?

An unresolved plugin prevents its guardrail and dependent models from loading. For a configured engine that fails during a request, blocking mode defaults to refusing the call. Explicit `on_error: allow` permits continuation on engine errors. Monitor mode observes without rewriting or refusing. Use those exceptions only after reviewing the consequences.

Operators can change plugin instances through configuration. Supporting another engine protocol requires an adapter, schema validation and tests in the gateway build. See [plugin contracts](../docs/plugins.md) and [extending the gateway](../docs/extending.md).

Next, read [how agents could operate gateways](19-agent-managed-gateways.md).
