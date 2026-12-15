# 4. Token observability and cost

## What is token observability?

Knowing what every call cost, in tokens and in money, and being able to attribute it to a caller, a
model and a moment. Without it, the only number available is the provider's invoice, which arrives
late, is aggregated across everything, and cannot answer "which key spent this?" or "what did that
one retry cost?".

## What does KalGateway record for a call?

One usage event per call that reached an upstream:

| Field | What it holds |
|---|---|
| `id`, `at`, `request_id` | Identity and time |
| `api_key_id` | Which caller key |
| `model`, `provider`, `upstream_model` | The client-facing name, the provider behind it, and the name the provider knows it by |
| `input_tokens`, `output_tokens`, `cached_tokens` | What the upstream reported |
| `cost_micros` | Cost in USD micros, when the model carries pricing |
| `status`, `error` | The outcome, as text, and the message when there was one |
| `latency_ms` | From the start of the request to the moment usage was recorded |

## How are tokens read?

From the `usage` object of the answer: `prompt_tokens` and `completion_tokens` for the OpenAI shape,
`input_tokens` and `output_tokens` for the Anthropic shape, and `cached_tokens` — or
`prompt_tokens_details.cached_tokens` — when the upstream reports it. An answer with no usage object
adds no tokens; the gateway does not estimate.

For a stream, a tap watches the bytes as they pass — looking at lines that begin with `data:` and
reading the last `usage` object it sees — and changes nothing about what the client receives. A
stream that never reports usage still ends normally, with no tokens recorded.

## How is cost computed?

A model may carry `pricing`: `input_micros_per_1k` and `output_micros_per_1k`, in USD micros per
1,000 tokens. Cost is

`(input_tokens × input_micros_per_1k + output_tokens × output_micros_per_1k) / 1000`

rounded down to a whole micro. It is computed only when the upstream reported usage and the model
carries pricing; otherwise the event has tokens but no cost.

## Which calls are recorded, and which are not?

| Outcome | Recorded as |
|---|---|
| The upstream answered, whatever the status | that status, as text |
| The last attempt failed at the transport level | `error`, with the message |
| An input guardrail blocked the call | `403`, with the message |
| A cache hit | not recorded |
| `401`, `403`, `404`, `429`, `501`, invalid JSON | not recorded |
| A call through the MCP or A2A gateway | not recorded: no tokens, no price |

The last row is deliberate. A gateway call has no usage to report, so inventing a zero-token event
for it would make the usage table lie about what happened. Those calls are counted in
`kalgateway_gateway_requests` and carry their own span instead.

## How do events reach the database?

With [a usage journal](../docs/policies.md#usage-delivery-and-retention), the gateway syncs events locally before returning and retries store writes. Optional retention converts older events to daily summaries and expires old summaries.

By default an event is queued in memory and written in batches: when `usage.batch_size`
events have queued, or `usage.flush_interval_ms` has passed, whichever comes first. The queue holds
4096 events; when it is full, new events are dropped and counted rather than slowing a request. A
batch the store refuses is logged and lost. `/status/config` reports `usage.written` and
`usage.dropped`, and a `dropped` that keeps climbing means the store cannot keep up.

Usage writes never bump the configuration revision and never appear in the changelog, so recording
traffic cannot trigger a reload.

## What is latency, exactly?

The time from the start of the request to the moment usage is recorded. For a stream that is when
the stream ends, so a long stream has a long latency by definition. It is recorded per call, in the
event and on the request span; it is not a metric.

## What else is observable?

- **Metrics**, scraped from `/metrics`: requests by endpoint and status, tokens by model and kind,
  failovers, rate-limit refusals, guardrail hits, guardrail engine calls by outcome, cache hits and
  misses, gateway calls by surface and name, and the state of the store and the snapshot.
- **Spans**: `kalgateway.request` per proxied request and `kalgateway.upstream` per attempt, with
  `kalgateway.mcp`, `kalgateway.a2a` and `kalgateway.a2a_card` for the gateways. A field is filled in when
  it becomes known.
- **Logs** to stdout, and exported with spans over OTLP when `telemetry.otlp` is set.

## How do monetary budgets work?

A [spending budget](../docs/budgets.md) applies across the selected caller keys and priced models.
The gateway reserves an estimated cost before dispatch. The shared ledger tracks daily, weekly and
monthly totals separately from minute windows and optional usage reports.

## What is not implemented?

- Per-project invoice reconciliation. Usage events identify caller keys.
- **Metrics over OTLP.** Traces and logs are exported; metrics are scraped.
- Exact provider tokenization and per-image or duration-based prices.

Next: [Retries, failover and resilience](05-retries-failover-and-resilience.md).
