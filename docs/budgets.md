# Spending budgets

A warehouse scanner, an employee and a background agent can each have an allowance and share the same team cap. KalGateway applies **every budget attached to the authenticated caller key**. A request cannot select a different budget by changing a user field, header or prompt.

## Upgrade safely

Schema 5 adds the daily ledger and batch ownership tables. Back up the store and inspect
`GET /admin/v1/resources?kind=budget` before upgrading. Earlier builds accepted arbitrary
budget documents and ignored them. Replace or remove any placeholder documents with the
control API before enabling traffic. An invalid budget stops the new configuration from
loading. Upgrade every instance before relying on shared spending controls.

## Set up a team

1. Give each device, user or agent a distinct caller key. Restrict its allowed models. Use the **Caller keys** page or `GET /admin/v1/api-keys` to find the key IDs. Keep the secret key values out of budget specs.
2. In **Models**, set a price for every permitted target, including failover targets. Prices are USD micros per 1,000 tokens. For example, `{"input_micros_per_1k":150,"output_micros_per_1k":600}` means $0.15 per million input tokens and $0.60 per million output tokens. Only set both to zero for an explicitly free target.
3. Open **Budgets → New budget**. Choose **team**, select the team's keys and enter a daily, weekly or monthly limit in USD. For example, give the team $20 per day and $250 per month. Add another budget scoped to **agent** for a single key with a $2 daily limit.
4. After the gateway loads the configuration revision, send a bounded request. Refresh **Budgets** to see each period's spend, including outstanding reservations. Use a zero cap to test refusal without sending a paid request.

Scope describes who owns a budget. Its name identifies the ledger and its key list defines membership. Multiple keys can represent one identity. A team needs no separate directory or `team` resource. A shared caller key cannot distinguish individual people. Unassigned keys have no spending limit. Provision restricted keys before distributing them and check the loaded revision on every gateway.

## Control API

The API accepts integer USD micros. One dollar equals 1,000,000 micros. Omit a period to leave it uncapped. Zero blocks paid requests. At least one limit and one distinct non-revoked caller key ID are required.

```bash
ADMIN=http://127.0.0.1:8001/admin/v1
curl -sS "$ADMIN/api-keys" -H "Authorization: Bearer $KALGATEWAY_ADMIN_TOKEN"

# Replace the example IDs with the issued IDs.
curl -sS "$ADMIN/resources/budget" -H "Authorization: Bearer $KALGATEWAY_ADMIN_TOKEN" \
  -H 'Content-Type: application/json' -d '{
    "name":"warehouse","spec":{
      "scope":"team","caller_key_ids":["scanner-key-id","agent-key-id"],
      "daily_micros":20000000,"weekly_micros":90000000,"monthly_micros":250000000
    }}'
curl -sS "$ADMIN/resources/budget" -H "Authorization: Bearer $KALGATEWAY_ADMIN_TOKEN" \
  -H 'Content-Type: application/json' -d '{
    "name":"stock-checker","spec":{
      "scope":"agent","caller_key_ids":["agent-key-id"],"daily_micros":2000000
    }}'
curl -sS "$ADMIN/budgets" -H "Authorization: Bearer $KALGATEWAY_ADMIN_TOKEN"
```

`GET /admin/v1/budgets` returns `data[]` with `name`, `spec` and `spent_nanos` for `daily`, `weekly` and `monthly`. Divide those totals by 1,000,000,000 for dollars. The ledger keeps sub-micro amounts that rounded usage reports can miss. Windows reset at 00:00 UTC every day, every Monday and on the first day of each month.

Use `PUT /admin/v1/resources/budget/{name}` with a complete `{"spec":{...}}` to change a cap or rotate member keys. The same name preserves previous spending, including when a period is added. `DELETE /admin/v1/resources/budget/{name}` removes enforcement after reload. Reusing the name picks up its existing totals. Historical spend before a budget existed is excluded. Back up the database with the ledger.

## What gets charged

Each priced attempt after a cache miss reserves against all applicable limits in a single database statement. Gateways on the same primary share the ledger. The store must be reachable to admit paid requests, even if usage logging is disabled. Unbudgeted inference keeps the in-memory configuration path. A hit in the gateway cache incurs no new inference charge.

For text, KalGateway estimates input from the serialized request's UTF-8 length plus 32 tokens of framing. It reserves the requested maximum output, accounting for multiple candidates. Provide a positive bound appropriate to the endpoint.

| Request | Output bound |
|---|---|
| Chat or text completions | `max_tokens` or `max_completion_tokens` |
| Anthropic Messages | `max_tokens` |
| Responses | `max_output_tokens` |
| Gemini or Vertex AI | `generationConfig.maxOutputTokens` |
| Bedrock Converse | `inferenceConfig.maxTokens` |
| Ollama generation or chat | `options.num_predict` |
| Embeddings | Input only |

Buffered replies settle against reported token counts. A stream awaits settlement at completion before the final EOF. Provider HTTP 4xx rejections release their reservation. Missing or incomplete counts, connection failures, interrupted streams and failed adjustments can leave the estimated amount charged. A retry reserves separately. Settlement belongs to the original UTC day. Check provider records before changing caps after an interruption.

**This is an estimated token-cost limit.** Tokenization, hidden prompts, reasoning, cached-token discounts, pricing tiers and provider fees can make invoices differ. If actual usage exceeds the estimate, the ledger records the higher cost and later requests can be refused. Keep provider-side hard limits for financial protection.

| Outcome | Meaning |
|---|---|
| HTTP 429 `budget_exceeded` | The reservation would exceed at least one limit. Reduce the output bound or wait for the period to reset. |
| HTTP 503 `budget_unavailable` | The ledger could not verify the reservation. |
| HTTP 403 | An assigned key selected an unpriced target or an unsupported transport. |
| HTTP 400 `budget_unsupported` | A paid generation lacks a bound or requests unsupported work such as media, tools or linked context. |

Anthropic clients receive the Messages error envelope. Keep budgeted calls to self-contained text or embeddings. Realtime, batch and transcription require keys without a monetary or token policy. MCP and A2A requests, external tool costs and [Watch explanations](scope-and-watch.md) are outside this ledger. Request and token rate limits use local or [shared minute windows](policies.md#rate-windows). There is no offline credit or automatic switch to local inference.
