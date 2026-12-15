# 3. Rate and token limits

## Why limit tokens and not only requests?

Because the request is not the unit of cost. Two calls that a request counter cannot tell apart —
a one-line question and a forty-page document — differ by orders of magnitude in price and in the
capacity they consume upstream. A limit in requests protects against a runaway loop; a limit in
tokens protects the budget and the provider quota. Most deployments want both.

## What does a limit policy contain?

| Field | Meaning |
|---|---|
| `requests_per_minute` | Optional, greater than zero. Checked before the call. |
| `tokens_per_minute` | Optional, greater than zero. Checked against the tokens the call used. |

At least one of the two is required. A caller key names a policy; a key without one is unlimited.

## What is the window?

A fixed one-minute bucket, counted separately per **caller key** and per **client-facing model**. The
bucket starts at the top of the minute and is discarded when the minute rolls over; there is no
sliding window and no carry-over. A refusal answers `Retry-After` with the whole seconds left in the
window.

## When is each limit checked?

- **Requests** are checked before the call. A refused call spends nothing, so a client that keeps
  hammering a limit does not push its own reset further away.
- **Tokens** are only known after a call has been made. The window records what every completed
  call reported, and a new call is refused once the window has already used its budget. That means
  the limit is enforced against the *next* call rather than the current one: one call can overshoot
  the budget, and the overshoot is visible in the usage events rather than hidden.

## What does a refusal look like?

`429 rate_limit_exceeded` with `Retry-After`, in the gateway's error shape, or the Anthropic error
shape on `/v1/messages`. It never reaches an upstream and is not written as a usage event. The
refusal is counted in `kalgateway_rate_limited`.

## Where do the counters live?

The default is a local map per process. Enable [persistent windows](../docs/policies.md#rate-windows) on all gateways using one primary to share a quota. Three such gateways then admit a combined 60 requests per minute for a key and model limited to 60. A failed admission check returns 503.

## Do token limits apply to MCP and A2A calls?

No. A call through the MCP or A2A gateway reports no tokens and has no price, so
`tokens_per_minute` never refuses one. `requests_per_minute` does apply, counted per key and per
server or agent, and a refusal is `429` with `Retry-After` before anything reaches the upstream.

## How do monetary budgets work?

A [spending budget](../docs/budgets.md) applies across the selected caller keys and priced models.
The gateway reserves an estimated cost before dispatch. The shared ledger tracks daily, weekly and
monthly totals separately from minute windows and optional usage reports.

## What is not implemented?

- **Sliding windows or burst allowances.** The window is a fixed minute.
- Team request and token limits per minute.
- Exact provider tokenization before dispatch. The gateway estimates input using UTF-8 bytes.

Next: [Token observability and cost](04-token-observability-and-cost.md).
