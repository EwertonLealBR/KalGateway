// What each resource page lists, and the template a new resource starts from.

import type { Resource } from "./api";
import { specText } from "./format";

export interface Column {
  header: string;
  value: (resource: Resource) => string;
  mono?: boolean;
}

export interface KindPage {
  kind: string;
  title: string;
  singular: string;
  description: string;
  hint: string;
  template: Record<string, unknown>;
  columns: Column[];
}

function names(value: unknown): string {
  if (!Array.isArray(value) || value.length === 0) {
    return "—";
  }
  return value.map((item) => String(item)).join(", ");
}

/** A list that means "every one" when it is empty. */
function allOrNames(value: unknown): string {
  if (!Array.isArray(value) || value.length === 0) {
    return "none";
  }
  if (value.length === 1 && value[0] === "*") return "all";
  return value.map((item) => String(item)).join(", ");
}

function count(value: unknown): string {
  return Array.isArray(value) ? String(value.length) : "0";
}

function targets(value: unknown): string {
  if (!Array.isArray(value) || value.length === 0) {
    return "—";
  }
  return value
    .map((item) => {
      const target = item as { model?: string; weight?: number };
      const weight = target.weight === undefined ? 1 : target.weight;
      return weight === 1 ? String(target.model) : target.model + " x" + weight;
    })
    .join(", ");
}

function pricing(value: unknown): string {
  if (value === null || value === undefined) {
    return "not priced";
  }
  const price = value as { input_micros_per_1k?: number; output_micros_per_1k?: number };
  return (
    String(price.input_micros_per_1k ?? 0) +
    " in / " +
    String(price.output_micros_per_1k ?? 0) +
    " out, micros per 1k"
  );
}

function ttl(value: unknown): string {
  const ms = Number(value);
  if (!Number.isFinite(ms)) {
    return "—";
  }
  if (ms >= 60_000) {
    return String(Math.round(ms / 60_000)) + " min";
  }
  return String(ms) + " ms";
}

export const KIND_PAGES: Record<string, KindPage> = {
  models: {
    kind: "model",
    title: "Models",
    singular: "model",
    description:
      "A client-facing name bound to an upstream model, with the credential it uses, what it costs, and the guardrails and cache policy it applies.",
    hint: "provider_key and upstream_model are required. pricing is optional: USD micros per 1,000 tokens. guardrails and cache_policy name other resources.",
    template: { provider_key: "openai-main", upstream_model: "gpt-4o-mini" },
    columns: [
      { header: "Provider key", value: (r) => specText(r.spec, "provider_key"), mono: true },
      { header: "Upstream model", value: (r) => specText(r.spec, "upstream_model"), mono: true },
      { header: "Pricing", value: (r) => pricing(r.spec.pricing) },
      { header: "Guardrails", value: (r) => names(r.spec.guardrails) },
      { header: "Cache policy", value: (r) => specText(r.spec, "cache_policy") },
    ],
  },
  routing: {
    kind: "routing_model",
    title: "Routing",
    singular: "routing model",
    description: "Choose how the gateway ranks healthy targets before retrying or falling back.",
    hint: "Choose priority, weighted_round_robin, health, latency, cost or capacity. Cost compares prices for 1,000 input and 1,000 output tokens. Capacity uses active requests and target weights. Set retries for extra attempts and cooldown_ms for failed targets.",
    template: {
      strategy: "priority",
      targets: [{ model: "my-model" }],
      retries: 1,
      cooldown_ms: 30000,
    },
    columns: [
      { header: "Strategy", value: (r) => specText(r.spec, "strategy") },
      { header: "Targets", value: (r) => targets(r.spec.targets) },
      { header: "Retries", value: (r) => specText(r.spec, "retries") },
      { header: "Cooldown", value: (r) => specText(r.spec, "cooldown_ms") + " ms" },
    ],
  },
  limits: {
    kind: "limit_policy",
    title: "Limits",
    singular: "limit policy",
    description:
      "A cap a caller key can carry. Requests are checked before the call; tokens are checked against what the call actually used. Windows are one minute, per key and per model.",
    hint: "At least one of requests_per_minute and tokens_per_minute is required, and each must be greater than zero.",
    template: { requests_per_minute: 60, tokens_per_minute: 100000 },
    columns: [
      { header: "Requests per minute", value: (r) => specText(r.spec, "requests_per_minute") },
      { header: "Tokens per minute", value: (r) => specText(r.spec, "tokens_per_minute") },
    ],
  },
  guardrails: {
    kind: "guardrail",
    title: "Guardrails",
    singular: "guardrail",
    description:
      "Rules a model applies to what clients send and what upstreams answer, and the engines it asks about them. A match can block the call or replace the match with [redacted]; monitor mode reports and changes nothing.",
    hint: "Each rule needs a name, a matcher (keyword, regex, email, phone, ssn or card) and an action (block or redact). keyword and regex rules also need a pattern. plugins names guardrail_plugin resources, which are asked about both sides of the call.",
    template: {
      input: [{ name: "email", matcher: "email", action: "redact" }],
      output: [],
    },
    columns: [
      { header: "Mode", value: (r) => specText(r.spec, "mode") },
      { header: "Input rules", value: (r) => count(r.spec.input) },
      { header: "Output rules", value: (r) => count(r.spec.output) },
      { header: "Plugins", value: (r) => names(r.spec.plugins) },
    ],
  },
  plugins: {
    kind: "guardrail_plugin",
    title: "Guardrail plugins",
    singular: "guardrail plugin",
    description:
      "A guardrail engine that runs outside the gateway: LLM Guard, Llama Firewall, Microsoft Presidio or NVIDIA NeMo Guardrails. KalGateway asks it about every message a guardrail covers and ships none of its code.",
    hint: "engine is llm_guard, llama_firewall, presidio or nemo_guardrails, and url is that service's base URL. on_error is block (the default) or allow. auth_token_env names an environment variable holding the bearer token: the token itself is never stored. nemo_guardrails also needs model, the name its rails call.",
    template: { engine: "llm_guard", url: "http://127.0.0.1:8000" },
    columns: [
      { header: "Engine", value: (r) => specText(r.spec, "engine") },
      { header: "URL", value: (r) => specText(r.spec, "url"), mono: true },
      { header: "On error", value: (r) => specText(r.spec, "on_error") },
      { header: "Timeout", value: (r) => specText(r.spec, "timeout_ms") + " ms" },
    ],
  },
  mcp: {
    kind: "mcp_server",
    title: "MCP servers",
    singular: "MCP server",
    description:
      "A Model Context Protocol server the gateway relays to. A client posts its JSON-RPC message to /mcp/{name} with a caller key; the gateway checks the key, the per-key access list, the request limit, the browser origin and the tool allowlist, then relays the message and the answer, streaming it as it arrives.",
    hint: "url is the server's MCP endpoint. auth_token_env names an environment variable holding the bearer token the gateway sends upstream; the token itself is never stored. allowed_tools lists the tools a caller may list and call; empty denies all tools. Use a single wildcard (*) for all tools. allowed_origins lists the browser origins that may reach the server; empty refuses every request that carries an Origin header. timeout_ms is how long the server has to start answering.",
    template: { url: "https://mcp.example.com/mcp" },
    columns: [
      { header: "URL", value: (r) => specText(r.spec, "url"), mono: true },
      { header: "Credential", value: (r) => specText(r.spec, "auth_token_env"), mono: true },
      { header: "Allowed tools", value: (r) => allOrNames(r.spec.allowed_tools) },
      { header: "Allowed origins", value: (r) => names(r.spec.allowed_origins) },
      { header: "Timeout", value: (r) => specText(r.spec, "timeout_ms") + " ms" },
    ],
  },
  a2a: {
    kind: "a2a_agent",
    title: "A2A agents",
    singular: "A2A agent",
    description:
      "An Agent2Agent agent the gateway relays to. The gateway serves the agent's card at /a2a/{name}/.well-known/agent-card.json with its own endpoint in place of the agent's, and relays JSON-RPC calls posted to /a2a/{name}.",
    hint: "url is the agent's JSON-RPC endpoint. card_url is where its card is published; leave it out to read /.well-known/agent-card.json on the endpoint's own origin. auth_token_env names an environment variable holding the bearer token the gateway sends upstream; the token itself is never stored. timeout_ms is how long the agent has to start answering.",
    template: { url: "https://agent.example.com/rpc" },
    columns: [
      { header: "URL", value: (r) => specText(r.spec, "url"), mono: true },
      { header: "Card URL", value: (r) => specText(r.spec, "card_url"), mono: true },
      { header: "Credential", value: (r) => specText(r.spec, "auth_token_env"), mono: true },
      { header: "Timeout", value: (r) => specText(r.spec, "timeout_ms") + " ms" },
    ],
  },
  cache: {
    kind: "cache_policy",
    title: "Cache",
    singular: "cache policy",
    description:
      "How long a model's answers are kept and who shares them. Only identical, non-streaming calls that answer 200 are stored; a routing model is never cached.",
    hint: "ttl_ms is between 1 and 86400000. max_entries is between 1 and 10000. scope is caller (each caller key has its own answers) or global.",
    template: { ttl_ms: 60000, scope: "caller", max_entries: 1000 },
    columns: [
      { header: "TTL", value: (r) => ttl(r.spec.ttl_ms) },
      { header: "Scope", value: (r) => specText(r.spec, "scope") },
      { header: "Max entries", value: (r) => specText(r.spec, "max_entries") },
    ],
  },
};
