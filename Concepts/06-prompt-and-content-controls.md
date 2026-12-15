# 6. Prompt and content controls

## What are prompt and content controls?

Everything a gateway can do to what goes out to a model and what comes back: refuse it, rewrite it,
truncate it, add to it, or let it through and record what matched. They exist because the prompt is
the one place where an application's data, its users' data and its instructions all meet, and
because the answer is text that may carry things the operator does not want to leave.

## What can a gateway control, and what cannot it?

A gateway sees the request body and the answer body. That is enough to:

- refuse a call before it costs anything;
- replace text in the request or in a buffered answer;
- record that a rule matched, without changing anything.

It is not enough to:

- make a model follow a rule. A guardrail can stop a prompt; it cannot make the answer true.
- see inside a stream without buffering it. Anything that must read the whole answer has to wait for
  it, which costs the first-token latency the caller asked for.
- see what a tool call did. A gateway in front of an MCP server sees the call and the result; the
  side effect happens at the server.
- judge intent. A keyword rule matches a word, not a plan.

## What does KalGateway control today?

**Guardrail rules, in the gateway.** A rule names a matcher — `keyword` (a case-insensitive
substring), `regex`, or one of the built-in personal-data shapes `email`, `phone`, `ssn` and
`card` — and an action: `block` refuses the call with `403 guardrail_blocked`, `redact` replaces
every match with `[redacted]`. A guardrail runs in `block` mode or `monitor` mode; in monitor mode
every match is reported and nothing changes. At most 32 rules per direction.

**Guardrail plugins, outside the gateway.** A guardrail can name up to eight engines — LLM Guard,
Llama Firewall, Presidio, NeMo Guardrails — that are asked about the same text over HTTP. They can
refuse, or return different text, which replaces exactly the string that was inspected.

**Which text is read.** Input rules look at message content — plain strings and the text inside
content blocks — the `system` field, and the `prompt` and `input` fields of the older endpoints.
Output rules look at `choices[].message.content`, `choices[].text`, Anthropic content blocks and
`completion`. The same list of pointers is used to read and to rewrite, so a rewrite always lands on
the string that was inspected, and fields that are not prose — `model`, `temperature`, tool schemas —
are never touched.

**When.** Input rules and input engines run before the upstream call, so a blocked request never
leaves the gateway and is still recorded as a usage event with status `403`. Output rules and output
engines run on a buffered answer, and again on a cache hit, because the cache stores what the
upstream said before any guardrail looked at it.

## What does KalGateway not control?

- **Prompt templates or a system prompt of its own.** The gateway does not add instructions to a
  request.
- **Truncation.** It does not shorten a prompt that is too long for a model.
- **Streaming answers.** A model with output rules or plugins refuses a request to stream.
- **Tool arguments and tool results** through the MCP gateway. Only tool names are filtered.
- **Per-caller policies.** Guardrails belong to a model, not to a key.
- **Moderation endpoints.** `/v1/moderations` is not served; use a guardrail engine for that.

## Why not buffer streams to apply output rules?

Because the first token is the latency a user notices, and because a client that goes away should
close the upstream stream rather than leave it running. Input-only policies can stream. With output checks enabled the gateway returns
`400 stream_requires_buffering` before dispatch. Retry with `"stream": false`.

Next: [Response caching](07-response-caching.md).
