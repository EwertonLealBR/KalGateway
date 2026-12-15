// A stand-in control API for the tests: canned answers, and the fixtures the
// pages expect. Nothing here talks to a gateway.

import { vi } from "vitest";

export function json(body: unknown, status = 200): Response {
  return new Response(JSON.stringify(body), {
    status,
    headers: { "content-type": "application/json" },
  });
}

export function text(body: string, status = 200): Response {
  return new Response(body, { status, headers: { "content-type": "text/plain" } });
}

export function noContent(): Response {
  return new Response(null, { status: 204 });
}

export type Route = (url: string, init: RequestInit | undefined) => Response;

export function stubFetch(route: Route) {
  const spy = vi.fn(async (input: unknown, init?: RequestInit) => {
    const url = typeof input === "string" ? input : String(input);
    return route(url, init);
  });
  vi.stubGlobal("fetch", spy);
  return spy;
}

export const status = {
  service: "kalgateway",
  version: "0.1.0",
  ready: true,
  snapshot: {
    revision: 3,
    loaded_at: "2026-01-02T03:04:05Z",
    resources: { model: 2, provider_key: 1 },
  },
  runtime: {
    revision: 3,
    loaded_at: "2026-01-02T03:04:05Z",
    models: 2,
    routes: 0,
    provider_keys: 1,
    caller_keys: 1,
    limit_policies: 0,
    guardrails: 0,
    cache_policies: 0,
    cached_answers: 0,
    warnings: [],
  },
  usage: { recording: true, written: 10, dropped: 0 },
  store: { healthy: true, schema_version: 4 },
};

export const usageEvent = {
  id: "u1",
  at: "2026-01-02T03:04:05Z",
  request_id: "r1",
  api_key_id: null,
  model: "gpt-4o-mini",
  provider: "openai",
  upstream_model: "gpt-4o-mini",
  input_tokens: 10,
  output_tokens: 5,
  cached_tokens: 0,
  cost_micros: 1234,
  status: "200",
  latency_ms: 120,
  error: null,
};

export const change = {
  revision: 1,
  subject_id: "s1",
  kind: "model",
  op: "create",
  actor: "admin-api",
  at: "2026-01-02T03:04:05Z",
};

export function resource(
  kind: string,
  name: string,
  spec: Record<string, unknown> = {},
): Record<string, unknown> {
  return {
    id: kind + "-" + name,
    kind,
    name,
    spec,
    revision: 1,
    created_at: "2026-01-02T03:04:05Z",
    updated_at: "2026-01-02T03:04:05Z",
  };
}

export const apiKey = {
  id: "k1",
  name: "app",
  key_prefix: "ki_abcdef",
  allowed_models: ["my-model"],
  allowed_mcp_servers: [],
  allowed_a2a_agents: [],
  limit_policy: null,
  expires_at: null,
  revoked_at: null,
  created_at: "2026-01-02T03:04:05Z",
};

export const metricsText = [
  "# HELP kalgateway_requests_total requests",
  'kalgateway_requests_total{status="200"} 4',
  'kalgateway_requests_total{status="500"} 1',
  "kalgateway_cache_hits_total 2",
  "kalgateway_cache_misses_total 2",
  "kalgateway_tokens_total 15",
  "",
].join("\n");


export interface Call {
  method: string;
  url: string;
  body: unknown;
  auth: string | null;
}

export interface GatewayState {
  status: unknown;
  resources: Record<string, Record<string, unknown>[]>;
  apiKeys: unknown[];
  usage: unknown[];
  changes: unknown[];
  metrics: string;
  createdKey: string;
  calls: Call[];
}

type Override = (call: Call) => Response | null;

/**
 * A whole control API in one stub: every endpoint the console uses answers
 * from `state`, and every call is recorded in `state.calls`. An override
 * may answer first, which is how a test makes an endpoint fail.
 */
export function gateway(overrides: Partial<GatewayState> = {}, override?: Override) {
  const state: GatewayState = {
    status: status,
    resources: {},
    apiKeys: [],
    usage: [],
    changes: [],
    metrics: metricsText,
    createdKey: "ki_live_plaintext",
    calls: [],
    ...overrides,
  };

  stubFetch((url, init) => {
    const method = (init?.method ?? "GET").toUpperCase();
    const body = typeof init?.body === "string" ? JSON.parse(init.body) : undefined;
    const auth = new Headers(init?.headers).get("Authorization");
    const call: Call = { method, url, body, auth };
    state.calls.push(call);

    const answer = override?.(call);
    if (answer !== null && answer !== undefined) {
      return answer;
    }

    const path = url.split("?")[0];
    if (path === "/admin/v1/metrics") {
      return text(state.metrics);
    }
    if (path === "/admin/v1/status") {
      return json(state.status);
    }
    if (path === "/admin/v1/usage") {
      return json({ data: state.usage });
    }
    if (path === "/admin/v1/changes") {
      return json({ data: state.changes });
    }
    if (path === "/admin/v1/budgets") return json({ data: [] });
    if (path === "/admin/v1/api-keys") {
      if (method === "POST") {
        return json({ ...apiKey, name: String(body?.name ?? apiKey.name), key: state.createdKey }, 201);
      }
      return json({ data: state.apiKeys });
    }
    if (path.startsWith("/admin/v1/api-keys/")) {
      return noContent();
    }
    if (path === "/admin/v1/provider-keys") {
      return json(
        resource("provider_key", String(body?.name ?? ""), {
          provider: body?.provider,
          ...(body?.base_url === undefined ? {} : { base_url: body.base_url }),
        }),
        201,
      );
    }
    if (path.startsWith("/admin/v1/provider-keys/")) {
      return noContent();
    }
    if (path.startsWith("/admin/v1/resources/")) {
      const parts = path.split("/").filter(Boolean);
      const kind = parts[3] ?? "";
      const name = parts[4] ?? String(body?.name ?? "");
      if (method === "DELETE") {
        return noContent();
      }
      return json(resource(kind, name, (body?.spec as Record<string, unknown>) ?? {}), method === "POST" ? 201 : 200);
    }
    if (path === "/admin/v1/resources") {
      const kind = new URL(url, "http://gateway.test").searchParams.get("kind") ?? "";
      return json({ data: state.resources[kind] ?? [] });
    }
    return json({ error: { code: "not_found", message: "no route for " + method + " " + url } }, 404);
  });

  return state;
}
