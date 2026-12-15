# Where does a gateway help?

A gateway is useful when several clients need the same routing, access or content rules. Start with one decision you want to make centrally, then test what happens when a dependency disappears.

## A development team shares a local model

Give an OpenAI-compatible server a provider key and expose its model as `dev-chat`. Issue a separate caller key to each application. Move the alias to a different upstream model during an upgrade. Clients keep their base URL and model name. Test both streaming and buffered requests before switching. An API-compatible endpoint can still differ in tool calling, context length and supported parameters.

**Watch** the active revision on each gateway, error codes and latency after the change. Keep the previous model spec available for a manual revert.

## A factory processes sensor summaries on site

Run the [edge profile](../docs/edge.md) on a Linux computer beside the devices. A collector rolls readings into summaries and sends them over HTTP to a local inference server through KalGateway. Give each collector its own expiring credential and a request limit. Keep administration private. The gateway accepts HTTP, so a site using MQTT needs a bridge.

If data must stay on site, configure only approved local targets, engines and telemetry destinations. Enforce that boundary in the network too. Disconnect the WAN and test inference, a restart with local storage and a full queue. At the configured concurrency cap, handle `503 gateway_busy` with bounded backoff and jitter. Keep durable buffering and decisions about stale readings in the collector.

## A support assistant handles private conversations

Put a redaction rule in front of a support model. Start with synthetic tickets and verify the body received by the model. If you need an external scanner, [choose its trust boundary](18-plugin-architecture.md) before sending it customer text. Require buffered answers for output inspection and prevent clients from selecting streams at the application boundary. Leave caching off until isolation and retention have been reviewed.

**Watch** refusals, scanner errors and dropped usage. A falling block count after a policy edit warrants inspection even if every call returns HTTP 200.

## A service needs an approved fallback

Expose two compatible models through a priority route. Exercise a retryable upstream failure and a bad client request separately. Confirm the [failover rules](05-retries-failover-and-resilience.md) and the provider recorded for each call. Both targets need equivalent data-handling approval and guardrails. A partially delivered stream cannot be replayed transparently.

## An agent reads tools and calls another agent

Expose an inventory MCP server with `allowed_tools` restricted to `stock_lookup`. Scope the caller to that server and the intended A2A agent. Test a direct call to an excluded tool as well as tool discovery. Restrict direct access to both backends so clients cannot bypass the gateway. Keep authorization for individual records in the inventory service.

**Check every permission list.** Empty model, MCP server, A2A agent and tool lists deny access. Prefer explicit names. Review [migrated wildcards](../docs/policies.md) after an upgrade. Isolate services that must be completely inaccessible. Never give a workload the admin token.

Next, read [why speed matters](17-why-speed-matters.md).
