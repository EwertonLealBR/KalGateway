# 5. Retries, failover and resilience

## What is the difference between a retry and a fallback?

A **retry** sends the same call to the same target again. A **fallback** sends it to a different
target. They look similar from the client's side and are very different in what they cost: a retry
against a target that is rate-limiting makes the rate limit worse, while a fallback moves the load
somewhere that can take it.

KalGateway does the second and not the first. A target that failed is put in cooldown and the next
target is tried; the same target is never called twice for one request.

## What is retried?

A routing model tries at most `retries + 1` targets, and never more targets than the route has. A
plain model has exactly one target and exactly one attempt. The next target is tried when the
upstream answers **408, 429 or any 5xx**, or when the call fails at the transport level. Each move is
counted in `kalgateway_failovers` and logged.

## What is never retried?

- **The same target.** Each target appears once in the plan.
- **A 4xx the upstream rejected** for any other reason. The caller's error is the useful answer, and
  another target would reject the same body the same way.
- **A body the gateway cannot translate** for the target: that is `400 invalid_request`, returned at
  once.
- **A guardrail refusal.** Policy is not a transport problem.
- **A guardrail engine that cannot answer.** There is no retry on an engine call: a slow engine is a
  timeout, and `on_error` decides what happens.
- **A stream that has already started.** Failover is decided on the upstream's status and headers,
  before any byte reaches the client. Once a stream is flowing, a break in the middle ends the
  stream; it cannot be restarted on another target without the client seeing a second answer.

## What does the client get when everything fails?

If the last attempt produced an answer — even a retryable one such as `503` — that answer goes back
to the client as it came, and the usage event records that status. If the last attempt failed at the
transport level, the client gets `502 upstream_error` and the event records `error` with the
message. If no target could be resolved at all, the answer is `502` with "no usable target for this
request".

## What is a cooldown?

A per-target timer. A failure puts the target in cooldown for the route's `cooldown_ms` — 30 seconds
by default, up to ten minutes — and a success clears it. A cooling target is moved to the back of
the plan, not removed from it: if every target is cooling down, the gateway still tries them rather
than refusing a call it might be able to serve. A cooldown of zero never hides a target.

There is no other backoff. The next target is tried immediately; the cooldown is what keeps a
failing target from being asked again on the next request.

## What about the client's own retries?

The gateway does not retry on the client's behalf beyond failover, and it does not hide its own
refusals. A `429` from a limit policy is final and carries `Retry-After`; a client that retries
immediately gets the same answer until the window rolls over.

## What else keeps the gateway up?

- **A failed store poll** does not take the gateway out of service: it keeps the configuration it
  has, sets `kalgateway_store_healthy` to 0 and logs the error.
- **A failed reload** keeps the previous runtime and is counted in
  `kalgateway_snapshot_reload_errors`.
- **A full usage queue** drops events and counts them rather than slowing a request.
- **A collector that is down** never blocks a request: export is batched on the gateway runtime.
- **Shutdown** on `SIGINT` or `SIGTERM` stops accepting connections, lets the listeners finish, and
  flushes the usage queue and the exporters.

## What is not implemented?

- **Hedging**: sending the same call to two targets and taking the first answer.
- **Circuit breakers** beyond the cooldown, and **health probes**: nothing checks a target that has
  not failed.
- **Backoff with jitter** between attempts.
- **Retrying a single target** with a different model or a smaller prompt.
- **Dead-lettering** usage events that the store refused; a failed batch is logged and lost.

Next: [Prompt and content controls](06-prompt-and-content-controls.md).
