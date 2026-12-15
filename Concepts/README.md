# Concepts

These guides explain how to design and operate a gateway. The final chapters separate
today's controls from the roadmap for agent-managed operations.

Read them in order for the whole picture, or jump to the question you have.

| Page | The questions it answers |
|---|---|
| [1. What an AI gateway is](01-what-is-an-ai-gateway.md) | What is it, what does it sit between, why not call providers directly, what must it never do |
| [2. Routing and load balancing](02-routing-and-load-balancing.md) | Six routing strategies, failover and cooldowns |
| [3. Rate and token limits](03-rate-and-token-limits.md) | Why token limits, fixed windows, what is counted, what a refusal looks like |
| [4. Token observability and cost](04-token-observability-and-cost.md) | What token observability is, how tokens are read, how cost is computed, what is not recorded |
| [5. Retries, failover and resilience](05-retries-failover-and-resilience.md) | Retry against fallback, what is retried, what is never retried, what happens when a target is down |
| [6. Prompt and content controls](06-prompt-and-content-controls.md) | What a gateway can and cannot control about a prompt, and what KalGateway controls |
| [7. Response caching](07-response-caching.md) | What response caching is, exact match against semantic, what is and is not cached |
| [8. Retrieval-augmented generation](08-retrieval-augmented-generation.md) | What RAG is, where a gateway fits, what KalGateway does and does not do |
| [9. LLM guardrails](09-llm-guardrails.md) | What an LLM guard is, rules in the gateway against engines outside it, failing closed |
| [10. MCP gateways](10-mcp-gateway.md) | What MCP is, why front it, relay against translate, tool allowlists |
| [11. A2A gateways](11-a2a-gateway.md) | What A2A is, what an agent card is, why a gateway rewrites one |
| [12. Why Rust](12-why-rust.md) | Why Rust for a gateway, what it buys, what it costs, how KalGateway uses it |
| [13. Benchmarks](13-benchmarks.md) | What was measured, how, the numbers, and what the numbers do not say |
| [14. Expandability](14-expandability.md) | The seams KalGateway grows through, the invariants that hold them, what adding a thing costs |
| [15. KalGateway at the edge](15-iot-and-edge.md) | Why a gateway belongs near the devices, what it costs to run there, what happens on a bad link, what it does not do |
| [16. Use cases](16-use-cases.md) | Local development, factory devices, support, failover and tool access |
| [17. Why speed matters](17-why-speed-matters.md) | Sequential calls, tail latency, bursts and edge capacity |
| [18. Plugin architecture](18-plugin-architecture.md) | Attach an engine, follow the data and choose failure behavior |
| [19. Agent-managed gateways](19-agent-managed-gateways.md) | Future delegation, human approval, transparency and rollback |
| [20. AI Gateway Scope and Watch](20-scope-and-watch.md) | Built-in read-only MCP tools and BYOK monitoring agent for rolling trends |

The reference pages for operators are in [docs/](../docs/README.md): every endpoint, every resource
field, every metric. Two of them are the hands-on companions to these pages:
[Integration](../docs/integration.md) and [Extending](../docs/extending.md).
