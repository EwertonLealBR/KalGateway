# AI Gateway Scope and AI Gateway Watch

Humans set policy and decide which exceptions warrant action. A gateway can count every response and check rolling trends even when nobody has the console open. Scope and Watch share that work inside one KalGateway process. Both are optional.

```text
Gateway counters and timings
           │
           ▼
  One-minute summaries ────► AI Gateway Scope ──► Read-only MCP clients
           │
           ▼
  AI Gateway Watch ────────► Evidence and suggested action in the console
           └── Optional explanation from an operator-selected model
```

## What does Scope tell an agent?

A monitoring client can use three read-only tools to ask whether the node is ready, compare two adjacent windows and inspect recent configuration changes. It uses a dedicated credential. It cannot retrieve prompts or secrets, update a route or acknowledge an incident. Read-only measurements are useful even when an operator prohibits sending data to an external model.

## When does Watch interrupt a human?

Imagine 5xx responses rising from 2 of 500 calls to 30 of 500 in adjacent five-minute windows. The observed rate rose from **0.4% to 6%**. With the default 5% threshold, Watch waits for a second breach before opening one incident. If a revision changed around the same time, inspect it alongside the upstream. Timing alone cannot establish causation.

A missing minute means coverage is incomplete. Watch holds back comparisons that need the missing evidence. A real minute with no traffic is still a sample. Review the chart, acknowledge the incident, or mute it while investigating. Watch keeps checking for recovery.

## What role does a model play?

Local rules detect the condition. With an approved model, a separate key and an explicit list of signals, Watch can ask for an explanation of a new incident. Only aggregate evidence for the selected signal leaves the node. A model failure leaves the rule-based incident intact. A suggestion grants no authority to act.

The node retains two hours of minute summaries and up to 32 incidents in memory. Restarting clears them. Use existing infrastructure and security monitoring for their respective responsibilities. Delegated configuration changes remain [future work](19-agent-managed-gateways.md).

See the [operator guide](../docs/scope-and-watch.md) for the MCP endpoint, rule examples, coverage and model limits. Return to the [concepts index](README.md).
