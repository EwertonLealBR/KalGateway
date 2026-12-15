# 9. LLM guardrails

## What is an LLM guard?

A policy on what may be sent to a model and what may be returned from it: no personal data, no
secrets, no prompts about a forbidden topic, no answers that leak a key. The word covers everything
from a regular expression to a model that classifies intent, which is why it helps to separate the
two kinds.

## Two places to run one

**In the gateway.** Deterministic matchers on the text: keywords, regular expressions, and
heuristics for the common shapes of personal data. Fast, cheap, predictable, and blind to meaning.

**In an engine outside the gateway.** A service that scans text with its own models or rules: a
prompt-injection classifier, a PII detector with real recognisers, a set of conversational rails. It
costs a network call per string and has its own availability, but it can judge what a regular
expression cannot.

KalGateway has both, and a guardrail can use both at once: its own rules run first, then the engines
it names are asked about the same text.

## What do the in-gateway rules look like?

| Field | Values |
|---|---|
| `name` | Unique within its direction; reported in errors, logs and metrics |
| `matcher` | `keyword`, `regex`, `email`, `phone`, `ssn`, `card` |
| `pattern` | Required for `keyword` and `regex`, not allowed for the others |
| `action` | `block` (the default) or `redact` |

A keyword is a case-insensitive substring. A regular expression is compiled when the guardrail is
written, so one that does not compile — or is larger than 1 MiB — is refused by the control API
rather than at request time. The built-in personal-data matchers are heuristics for the common
shapes, not a substitute for a dedicated detector. A redaction replaces every match with
`[redacted]`, and only in the strings that were inspected.

A guardrail runs in `block` mode or `monitor` mode. In monitor mode every match is reported and
nothing is refused or rewritten — the way to see what a policy would do before it does it.

## Which engines can a guardrail ask?

| `engine` | Service | What it is asked | What it can answer |
|---|---|---|---|
| `llm_guard` | The LLM Guard API | `POST /analyze/prompt`, `POST /analyze/output` | A refusal, or sanitized text |
| `llama_firewall` | A sidecar in `plugins/llama-firewall` | `POST /scan` | A refusal; it cannot rewrite |
| `presidio` | The Presidio analyzer, and its anonymizer | `POST /analyze`, then `POST /anonymize` when the action is `redact` | A refusal, or anonymized text |
| `nemo_guardrails` | The NeMo Guardrails API server | `POST /v1/checks` | A refusal, or the rail's text |

KalGateway ships the adapters and none of the engines: each runs as its own service, under its own
licence. The engine decides its own policy — which scanners run, which entities count, which rails
are configured — and the gateway passes the text and the options in the spec.

One engine call per string per plugin, in order, so a later plugin sees what an earlier one
returned. A long conversation costs one call per message per plugin, and each waits for the one
before it.

## What happens when an engine cannot answer?

A timeout, a connection that fails, a status other than 2xx, an answer with a field missing, an
`auth_token_env` variable that is not set, and a string longer than 64 KiB are all errors — never a
pass. `on_error` decides what happens:

| `on_error` | What the gateway does |
|---|---|
| `block` (the default) | Refuses the call with `403 guardrail_blocked` |
| `allow` | Lets the call through and logs the failure |

There is no retry: a slow engine is a timeout, and `timeout_ms` — 3,000 ms by default, 50 to 60,000 —
bounds one call. The default is fail closed, because an engine that is down must not quietly stop
guarding.

## When do they run?

Input rules and engines run before the upstream call, so a refusal never leaves the gateway and is
recorded as a usage event with status `403`. Output rules and plugins require buffered answers. The gateway
refuses streams and checks a cached answer again on every hit. A guardrail in
monitor mode still asks its engines and counts what they say.

## What is counted?

`kalgateway_guardrail_hits` by policy, direction and action; `kalgateway_guardrail_plugin_calls` by
policy, plugin, direction and outcome — `clean`, `rewritten`, `blocked` or `error`. A rewrite and a
refusal are logged with the engine's own reason; the text itself is never written to the log.

## What is not implemented?

- Prompt-injection classification inside the gateway.
- Guardrails per caller key; a guardrail belongs to a model.
- Guardrails on MCP tool results or on A2A messages.
- Output scanning of streams.
- Engine protocols beyond the four above.
- Telling which scanner, recognizer or rail objected: the gateway reports what the engine returned.

Next: [MCP gateways](10-mcp-gateway.md).
