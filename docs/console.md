# Console

The console is a small web application for the control API. The gateway serves it from the control
listener, so the page and the API share an origin and no cross-origin access is needed.

## Build it

The Docker image includes the console. For a source build, follow the
[quickstart](quickstart.md#build-and-run) to build `console/dist` before compiling
the gateway. A headless build returns HTTP 404 at `/console`.

For development, run `npm run dev` in `console/`. The development server proxies
`/admin` and `/console-api` to the gateway on `127.0.0.1:8001`.

## Serve it

| Path | Answer |
|---|---|
| `/console`, `/console/` | The page. |
| `/console/<file>` | An embedded file, looked up by its exact name. |
| `/console/<route>` | The page again, for a client-side route such as `/console/models`. |
| `/console/<unknown file>` | `404`. |

Files under `assets/` carry a fingerprinted name and are served `public, max-age=31536000,
immutable`; everything else is `no-store`. The console reads two endpoints on the control listener
that the control API does not expose on its own: `/admin/v1/status` and `/admin/v1/metrics`, both
available to authenticated control identities. The other calls it makes are the control API calls described in
[Control API](control-api.md).

## Sign in

Sign in with a [personal control token](policies.md#individual-control-identities) or `KALGATEWAY_ADMIN_TOKEN`. The console shows your identity and role. Read-only pages disable editing. The token is kept in the tab's `sessionStorage`,
sent as a bearer token on control API calls, and dropped when the tab closes or when you choose Sign out.
A control API answer of `401` signs the console out, so a token that is no longer valid does not leave a
half-working page behind.

The static files are served without a token because they hold no secrets, which means the console
must only be reachable where you would expose the control API. The control API never returns stored provider secrets or existing caller keys.

## First model and playground

Administrators can open **Playground → Connect model** at any time. On an empty
installation the overview offers a shortcut. Skip the form if you already have
a configured model and key.

1. Choose Ollama with an installed model, or an OpenAI-compatible HTTPS endpoint
   and provider credential. Use the address reachable from the gateway. With the
   Docker launcher, `host.docker.internal` points to the host. A host service bound
   only to loopback may require a private network configuration. A native gateway
   can use `http://127.0.0.1:11434/v1`.
2. Set an upstream model, a gateway alias and an optional requests-per-minute
   limit. Save to issue a key for just that alias, with no MCP or A2A access.
   If interrupted, reopen the form with the same settings. It checks names and
   mappings before reusing matching resources, including the existing provider
   credential. Use **Provider keys** to replace an invalid credential.
3. Save the new caller key immediately. If it already exists, paste your saved
   value or create a replacement. **Copy curl** uses a key placeholder and a
   sample prompt. The caller key and prompt stay in memory until you leave the page.
4. Choose **Send** to make a real, potentially billable request. The same-origin
   path `/console-api/v1/chat/completions` accepts a caller key and applies the
   proxy's routing, limits, budgets and guardrails. Only chat and model listing
   are mounted under this prefix. A caller authentication error leaves the
   console session intact.
5. First content measures time to the first nonempty streaming delta. Buffered
   responses show total time only. Recorded usage may arrive later, matched by
   request ID. Missing usage or pricing is shown as unavailable. **Stop** cancels
   the fetch. After a stream has opened, a disconnect records 499 and releases
   capacity. A provider may still charge for work performed. The gateway retains
   the budget reservation for an interrupted stream.

## What it shows

**Budgets** shows spending meters for each daily, weekly and monthly allowance. Select caller
keys when creating or editing a [budget](budgets.md). Choose **Refresh** for current totals.
**Provider keys** includes [native provider settings](provider-compatibility.md) and base URL hints.

When [Scope or Watch](scope-and-watch.md) is enabled, the overview shows the last 5, 15 or
60 completed minutes and the preceding window. Inspect coverage before comparing them.
Watch groups repeated alerts into incidents. Acknowledgement and mute controls only affect
that incident. Model suggestions appear separately from the measurements.

**Overview** shows the last check time and can refresh every 15 seconds while the tab
is visible. Automatic refresh starts off. **Monitor** hides navigation and enables
refresh while visible. Choose **Exit monitor** or press Escape to restore the previous setting.
The session retains full admin privileges. Keep the display inside a trusted area.

The outcomes ring groups responses by HTTP status. Each bar in the request rate chart
uses the counter change divided by elapsed time between checks. The chart holds up to 30
intervals in this tab and resets on an unavailable scrape or decreasing counter. Hover,
focus or tap a latency bar for the model, status, time and duration.

The console distinguishes unavailable data
from zero traffic, shows a setup checklist for missing model access and warns about stale
configuration or dropped usage. The gateway panel reports request limits, occupied slots,
overload refusals and the upstream read timeout. The latency chart uses the last 25 recorded
events with available timings, oldest first. Recent usage comes from the store and may
include other nodes sharing it. Traffic counters belong to the current process.

- traffic figures from the metrics — requests and how many of them answered 4xx or 5xx, tokens
  reported by upstreams, the cache hit rate with its hits and misses, and the cost of the most
  recent calls;
- the gateway itself — version, readiness, store health, the snapshot revision and when it was
  loaded, usage events written and dropped, the schema version, the number of resources per kind,
  and any configuration warnings;
- the most recent usage events and the most recent changes.

**Models, Routing, Limits, Guardrails, Guardrail plugins, Cache, MCP servers and A2A agents** each
list the resources of one kind in a table with the columns that matter for that kind, and create,
edit and delete them.

**Provider keys** creates an upstream credential and lists the ones that exist; the secret is sent
once and never shown again.

**Caller keys** creates a caller key and shows the plaintext once, in a panel to copy from, then
lists the keys with their prefix, allowed models, allowed MCP servers, allowed A2A agents, limit
policy, expiry and state. Empty selections deny that category. Selecting all current and future entries grants wildcard access. Revoking a key
keeps the row and marks it revoked.

## Editing

Edit resource specifications and guardrail rules as JSON. Start with the template
for that resource and consult the [field reference](resources.md). The console
displays validation errors from the control API. Deleting a resource or revoking
a key requires a second click.

For longer-term analysis, use the [metrics and usage endpoints](observability.md)
and [change history](control-api.md).
