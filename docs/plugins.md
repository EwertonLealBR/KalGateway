# Guardrail plugins

A guardrail plugin is a guardrail engine that runs outside the gateway. KalGateway ships the
adapters and none of the engines: LLM Guard, Llama Firewall, Microsoft Presidio and NVIDIA NeMo
Guardrails each run as their own service, under their own licence, and KalGateway asks them about
text over HTTP.

A plugin is a resource of kind `guardrail_plugin`. A guardrail names the plugins it uses in
`plugins`, and a model names guardrails as before.

## How a call goes through them

For each guardrail a model applies, in this order:

1. The guardrail's own rules run, in the gateway.
2. Each plugin the guardrail names is asked about every prose string of the body: message
   content, the system prompt, `prompt` and `input` on the way in; `choices[].message.content`,
   `choices[].text` and Anthropic content blocks on the way out. One engine call per string per
   plugin, in order, so a later plugin sees what an earlier one returned.
3. An engine answers one of three ways: nothing to report, different text, or a refusal.
   Different text replaces exactly the string that was inspected. A refusal answers
   `403 guardrail_blocked` with the rule set to `<plugin>: <reason>`.

Input plugins run before the upstream call, so a refusal never leaves the gateway and is recorded
as a usage event with status `403`. Models with plugins require buffered responses. The proxy refuses streaming
requests and checks cached answers again on every hit.

Monitor mode counts findings without refusing or rewriting content. Streaming restrictions still apply.

### When an engine cannot answer

A timeout, a connection that fails, a status other than 2xx, an answer with a field missing, an
`auth_token_env` variable that is not set, and a string longer than 64 KiB are all errors, never
a pass. `on_error` decides what happens:

| `on_error` | What the gateway does |
|---|---|
| `block` (the default) | Refuses the call with `403 guardrail_blocked`. An engine that is down must not quietly stop guarding. |
| `allow` | Lets the call through and logs the failure. |

There is no retry. A slow engine is a timeout, and `timeout_ms` — 3,000 ms by default, 50 to
60,000 — bounds one call.

### Tokens

`auth_token_env` is the name of an environment variable holding a bearer token, not the token
itself: nothing secret is stored in the database. It is read when the engine is called, so a
gateway that starts without it fails its calls under `on_error` instead of guarding nothing. Only
bearer tokens are supported.

## The engines

| `engine` | Service | What KalGateway calls | What it can answer |
|---|---|---|---|
| `llm_guard` | The LLM Guard API | `POST /analyze/prompt`, `POST /analyze/output` | A refusal when a scanner fails the text; the scanner's sanitized text when one rewrote it. |
| `llama_firewall` | The sidecar in `plugins/llama-firewall` | `POST /scan` | A refusal. It cannot rewrite, so `human_in_the_loop_required` is treated as a block. |
| `presidio` | The Presidio analyzer, and its anonymizer | `POST /analyze`, then `POST /anonymize` when the action is `redact` | A refusal, or the anonymized text. |
| `nemo_guardrails` | The NeMo Guardrails API server | `POST /v1/checks` | A refusal when a rail blocks; the rail's text when a rail modified it. |

The engine decides its own policy: which scanners run, which entities count, which rails are
configured. KalGateway passes the text and the options in [Resources](resources.md), and reports
what comes back.

### llm_guard

The API service in the [llm-guard](https://github.com/protectai/llm-guard) repository,
`llm_guard_api`. That repository is archived: it is read-only and no longer maintained, and the
service still runs from it. Its `docker-compose.yml` builds the image and maps port 8000:

```bash
cd llm_guard_api
docker compose up --build      # http://127.0.0.1:8000
```

Which scanners run is set in `config/scanners.yml`, and `APP_PORT` moves the port. When the
service is configured for bearer authentication, point `auth_token_env` at the variable holding
that token. `scanners_suppress` leaves scanners out of a call.

### llama_firewall

[Llama Firewall](https://github.com/meta-llama/PurpleLlama/tree/main/LlamaFirewall) is a Python
library with no server, so this repository carries a small sidecar for it in
`plugins/llama-firewall`. It takes one message and returns the library's own decision.

```bash
cd plugins/llama-firewall
pip install -r requirements.txt
LLAMA_FIREWALL_TOKEN=change-me uvicorn server:app --host 127.0.0.1 --port 8080
```

`LLAMA_FIREWALL_USER_SCANNERS` and `LLAMA_FIREWALL_ASSISTANT_SCANNERS` choose the scanners for
the two roles KalGateway sends, `prompt_guard` and `code_shield` by default. PromptGuard downloads
its model on first use, so the first scan can take a while. `LLAMA_FIREWALL_TOKEN` is optional;
when it is set, point `auth_token_env` at the variable holding it.

### presidio

The analyzer and, for redaction, the anonymizer. Both are Flask services, and the images are
published under the Data Privacy Stack organisation:

```bash
docker run -d -p 5002:3000 ghcr.io/data-privacy-stack/presidio-analyzer:latest
docker run -d -p 5001:3000 ghcr.io/data-privacy-stack/presidio-anonymizer:latest
```

`url` is the analyzer. With the default `action: block` a finding refuses the call. With
`action: redact` the analyzer's findings are sent to `anonymizer_url` and the text it returns
replaces the original. `language` defaults to `en`; `entities` limits which entity types count,
and `score_threshold` (0 to 1) the lowest score that does.

### nemo_guardrails

The API server of [NeMo Guardrails](https://github.com/NVIDIA-NeMo/Guardrails), started with your
rails configuration. KalGateway calls `POST /v1/checks`, which runs the rails over a message
without generating an answer, and leaves the rail types to the server: it detects them from the
role of the message KalGateway sends, a user message on the way in and an assistant message on the
way out.

`model` is required because the endpoint requires it, and the server replaces its configuration's
main model with that name, so it must be a model the configuration can reach. `config_ids` names
the configurations to combine; leave it out to use the server's default.

## Declaring one

```bash
# the engine
curl -X POST localhost:8001/admin/v1/resources/guardrail_plugin \
  -H "Authorization: Bearer $KALGATEWAY_ADMIN_TOKEN" -H 'Content-Type: application/json' \
  -d '{"name":"llm-guard","spec":{"engine":"llm_guard","url":"http://127.0.0.1:8000"}}'

# a guardrail that asks it, on top of its own rules
curl -X POST localhost:8001/admin/v1/resources/guardrail \
  -H "Authorization: Bearer $KALGATEWAY_ADMIN_TOKEN" -H 'Content-Type: application/json' \
  -d '{"name":"safety","spec":{"input":[{"name":"email","matcher":"email","action":"redact"}],"plugins":["llm-guard"]}}'
```

Every field is in [Resources](resources.md). A plugin a guardrail names cannot be deleted: the
control API refuses with `400`, because a guardrail that lost its engine would keep guarding
with its rules alone.

## What is counted and logged

`kalgateway_guardrail_plugin_calls` counts every engine call by `policy`, `plugin`, `direction` and
`outcome` — `clean`, `rewritten`, `blocked` or `error`. A rewrite and a refusal are logged at
`info` with the engine's own reason; an engine that could not answer is logged at `warn` with the
error. The text itself is never written to the log.

## Limits

- One engine call per string per plugin, made in order. A long conversation costs one call per
  message per plugin, and each one waits for the one before it.
- A string longer than 64 KiB is not sent: the plugin reports an error and `on_error` decides.
- Requests for streams on models with plugins return `400 stream_requires_buffering`.
- KalGateway keeps no engine answers. Every call, including a cache hit, asks the engines again.
- The engines are separate services with their own availability, latency and licence, and none
  of them authenticates by default. Keep them on a private network or set a token.
- KalGateway reports what an engine returns, and cannot tell which scanner, recognizer or rail
  objected beyond that.
