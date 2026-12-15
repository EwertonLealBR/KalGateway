# 7. Response caching

## What is response caching?

Answering a call from a previous answer instead of asking the model again. For a gateway it is the
cheapest possible win: a hit costs no upstream call, no tokens and no latency beyond the lookup, and
a great deal of real traffic — a FAQ bot, a classifier, a document pipeline — asks the same question
with the same parameters many times.

## Exact match or semantic?

**Exact match** keys an answer on the request itself: the same caller scope, endpoint, model and
body means the same answer. **Semantic caching** keys on meaning: a differently worded question that
means the same thing hits the same entry, usually through an embedding.

KalGateway is exact match, and only that. The key is the SHA-256 of the caller scope, the endpoint, the
model and the request body serialised to canonical JSON, each part length-prefixed so no two
different calls can produce the same material. Canonical JSON means the order of fields in the body
does not matter; every other difference does.

## What is cached?

- Only a **non-streaming** answer with status **200**.
- Only for a **plain model**. A routing model is never cached, because it may pick another target
  next time and the caller would get a different model for the same request.
- Only for a model that **names a cache policy**.
- What is stored is the **upstream body before any guardrail looked at it**, so output guardrails and
  output engines run again on every hit. Changing a guardrail does not leave stale answers that
  bypass it.

## What is not cached?

Streams, answers from routing models, any status other than 200, and anything from a model without a
cache policy.

## What does a policy contain?

| Field | Default | Range |
|---|---|---|
| `ttl_ms` | required | 1 to 86 400 000 (24 hours) |
| `scope` | `caller` | `caller` or `global` |
| `max_entries` | 1000 | 1 to 10 000 |

`caller` gives each caller key its own answers; `global` shares them across callers, which is what
you want for a public FAQ and not what you want when two callers' prompts differ in ways the body
does not show. `max_entries` is compared against every answer the gateway currently holds, not only
those of that policy; expired entries are dropped first, then the oldest.

## What does a hit look like to the caller?

The same body, with `x-kalgateway-cache: hit` — a miss carries `miss`. A hit is not written as a usage
event and adds no tokens to the key's limit window, because nothing was spent. Hits and misses are
counted in `kalgateway_cache_hits` and `kalgateway_cache_misses`.

## Where does the cache live?

In the gateway process. One gateway caches for itself; several gateways each keep their own, so a
call cached on one is a miss on the next. Cache lookups stay local even when the gateway uses shared
minute windows and budgets.

## What is not implemented?

- **Semantic or embedding-based caching.**
- **A shared cache** across gateways.
- **Caching streams**, or replaying a stored stream.
- **Caching MCP listings or A2A cards.**
- **Invalidation**: there is no endpoint to drop an entry or a model's answers; entries leave by TTL
  or by eviction.
- **Warming** the cache before traffic arrives.

Next: [Retrieval-augmented generation](08-retrieval-augmented-generation.md).
