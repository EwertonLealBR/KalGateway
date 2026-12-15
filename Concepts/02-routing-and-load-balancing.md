# 2. Routing and load balancing

## What is multi-LLM load balancing?

One client-facing name that stands in front of several upstream models. The caller asks for
`chat`; the gateway decides whether that means the primary model, the cheap one, the one in another
region, or the first of them that answers. The caller never learns which target served the call, and
does not have to change when the fleet behind the name does.

Two different motives are usually mixed together under the word:

- **Spreading load** across targets that can all serve the call, so capacity is used evenly.
- **Failing over** to a target that can serve the call when the preferred one cannot.

A gateway has to do both, and it has to be explicit about which is which, because the two want
different orders.

## How does KalGateway express it?

A **model** is a client-facing name bound to one upstream model through one provider key. A
**routing model** is a client-facing name in front of one to sixteen models:

| Field | Default | What it does |
|---|---|---|
| `targets` | | One to sixteen `{"model": name, "weight": n}` entries; every model must exist |
| `strategy` | `priority` | `priority`, `weighted_round_robin`, `health`, `latency`, `cost` or `capacity` |
| `retries` | 1 | Extra attempts after the first, 0 to 4 |
| `cooldown_ms` | 30000 | How long a failing target is skipped, 0 to 600000 |
| `targets[].weight` | 1 | 1 to 1000; used by weighted round robin and capacity |

A routing model cannot share its name with a model, and it appears in `GET /v1/models` next to the
models, with `owned_by` set to `kalgateway`.

## What order do the targets come in?

The router returns every target of the route, in the order to try them:

1. Targets that are **not cooling down**, in the order the strategy asks for.
2. Targets that **are cooling down**, after the healthy ones, in the same kind of order.

Nothing is removed from the plan. A cooling target is a last resort, not an outage: if every target
is cooling down, the gateway still tries them rather than refusing a call it might be able to serve.

## What is the difference between the strategies?

- **`priority`** keeps the declaration order. The first target takes every call; the rest exist as
  failover. This is the right choice when one model is the product and the others are backups.
- **`weighted_round_robin`** spreads calls in proportion to the weights, using smooth weighted
  round robin: a route of weights 3 and 1 sends three calls to the first target and one to the
  second in every four, rather than alternating in bursts. This is the right choice when several
  targets can serve the call and you want capacity shared.
- **`health`** prefers targets with fewer recent failures.
- **`latency`** samples each target and prefers the fastest recent response.
- **`cost`** compares configured prices for a balanced input and output workload.
- **`capacity`** divides projected active requests by target weight.

See the [ranking rules](../docs/policies.md#routing-strategies) for sampling and cost assumptions.

Weighted round robin advances once per request, for the target that request will use first, so ordering the
rest of the plan cannot make one request count as several in the rotation.

## How does failover work?

At most `retries + 1` targets are tried, and never more than the route has. A target fails over to
the next one when the upstream answers **408, 429 or any 5xx**, or when the call fails at the
transport level. A failure puts that target in cooldown for `cooldown_ms`; a success clears it. The
attempt that moved on is counted in `kalgateway_failovers`.

## What is never retried?

- A **4xx the upstream rejected** for any other reason — a bad request, a bad key, a model that
  does not exist there. Trying the same body against another target would fail the same way, and
  the caller's error is the useful answer.
- A body the gateway **cannot translate** for the target.
- A **guardrail refusal**. Policy is not a transport problem.
- The **same target twice**. Failover moves sideways; it does not hammer a target that just
  refused.

## Where do weights and cooldowns live?

In the gateway process. With several gateways against one database, each keeps its own rotation and
its own cooldowns, so distribution is even in aggregate rather than exact per request, and a target
one gateway has cooled down is still warm on the next. This is a deliberate trade: no shared state
means no lock and no database round trip on the request path.

## What is not implemented?

- **Active health checks**. There is no background probe.
- **Semantic routing**: choosing a target from what the prompt is about.
- **Sticky sessions**: sending one conversation's calls to the target that has its context.
- **Cross-gateway state**: a shared rotation or a shared cooldown.

## How would a new strategy be added?

The router's plan is one function over an ordered target list, and the strategy is an enum in the
core spec. Adding one means a variant, its wire name, its validation, and a branch in `select` —
the failover, cooldown and retry logic around it does not change. [Extending](../docs/extending.md)
walks through it.

Next: [Rate and token limits](03-rate-and-token-limits.md).
