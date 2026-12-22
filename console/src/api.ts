// The control API, as the console reads and writes it.
//
// Every call carries the admin token the operator signed in with. The token
// lives in sessionStorage: it is gone when the tab closes.

const TOKEN_KEY = "kalgateway.admin_token";
export const UNAUTHORIZED_EVENT = "kalgateway:unauthorized";

export class ApiError extends Error {
  readonly status: number;
  readonly code: string;

  constructor(status: number, code: string, message: string) {
    super(message);
    this.name = "ApiError";
    this.status = status;
    this.code = code;
  }
}

export function getToken(): string | null {
  return sessionStorage.getItem(TOKEN_KEY);
}

export function setToken(token: string | null): void {
  if (token === null) {
    sessionStorage.removeItem(TOKEN_KEY);
  } else {
    sessionStorage.setItem(TOKEN_KEY, token);
  }
}

function authHeaders(): Headers {
  const headers = new Headers();
  const token = getToken();
  if (token) {
    headers.set("Authorization", "Bearer " + token);
  }
  return headers;
}

async function request<T>(path: string, init: RequestInit = {}): Promise<T> {
  const headers = authHeaders();
  if (init.body !== undefined) {
    headers.set("Content-Type", "application/json");
  }

  const response = await fetch(path, { ...init, headers });
  if (response.status === 401) {
    window.dispatchEvent(new Event(UNAUTHORIZED_EVENT));
  }
  if (response.status === 204) {
    return undefined as T;
  }

  const text = await response.text();
  let data: unknown = null;
  if (text.length > 0) {
    try {
      data = JSON.parse(text);
    } catch {
      data = null;
    }
  }

  if (!response.ok) {
    const error = (data as { error?: { code?: string; message?: string } } | null)?.error;
    throw new ApiError(
      response.status,
      error?.code ?? "error",
      error?.message ?? (text.length > 0 ? text : response.statusText)
    );
  }
  return data as T;
}

export interface Resource {
  id: string;
  kind: string;
  name: string;
  spec: Record<string, unknown>;
  revision: number;
  created_at: string;
  updated_at: string;
}

export interface ApiKey {
  id: string;
  name: string;
  key_prefix: string;
  allowed_models: string[];
  allowed_mcp_servers: string[];
  allowed_a2a_agents: string[];
  limit_policy: string | null;
  expires_at: string | null;
  revoked_at: string | null;
  created_at: string;
}

export interface CreatedApiKey extends ApiKey {
  key: string;
}

export interface UsageEvent {
  id: string;
  at: string;
  request_id: string;
  api_key_id: string | null;
  model: string | null;
  provider: string | null;
  upstream_model: string | null;
  input_tokens: number | null;
  output_tokens: number | null;
  cached_tokens: number | null;
  cost_micros: number | null;
  status: string | null;
  latency_ms: number | null;
  error: string | null;
}

export interface Change {
  revision: number;
  subject_id: string;
  kind: string;
  op: string;
  actor: string;
  at: string;
}

export interface Status {
  identity?: { name: string; role: "viewer" | "operator" | "admin" };
  monitoring?: Monitoring["features"];
  service: string;
  version: string;
  ready: boolean;
  snapshot: { revision: number; loaded_at: string; resources: Record<string, number> };
  runtime: {
    revision: number;
    loaded_at: string;
    models: number;
    routes: number;
    provider_keys: number;
    caller_keys: number;
    limit_policies: number;
    guardrails: number;
    cache_policies: number;
    cached_answers: number;
    warnings: string[];
  };
  proxy?: {
    max_body_bytes: number;
    max_response_bytes?: number;
    persistent_limits?: boolean;
    max_in_flight: number | null;
    in_flight: number | null;
    read_timeout_ms: number | null;
    overloaded: number;
    profile?: "balanced" | "high_throughput" | "edge";
    access_logs_dropped?: number;
    access_log_every?: number;
    upstreams?: {
      providers: number;
      active: number;
      limit: number;
      waiting: number;
      refused: number;
      increases: number;
      decreases: number;
      throttled: number;
    };
  };
  usage: { journal_pending?: number | null; recording: boolean; written: number; dropped: number };
  store: { healthy: boolean; schema_version: number };
}

export interface NewProviderKey {
  name: string;
  provider: string;
  base_url?: string;
  api_key: string;
}

export interface NewApiKey {
  name: string;
  allowed_models: string[];
  allowed_mcp_servers: string[];
  allowed_a2a_agents: string[];
  limit_policy?: string | null;
  expires_at?: string | null;
}

export async function listResources(kind?: string): Promise<Resource[]> {
  const query = kind ? "?kind=" + encodeURIComponent(kind) : "";
  const body = await request<{ data: Resource[] }>("/admin/v1/resources" + query);
  return body.data;
}

export function createResource(kind: string, name: string, spec: unknown): Promise<Resource> {
  return request<Resource>("/admin/v1/resources/" + encodeURIComponent(kind), {
    method: "POST",
    body: JSON.stringify({ name, spec }),
  });
}

export function replaceResource(kind: string, name: string, spec: unknown): Promise<Resource> {
  return request<Resource>(
    "/admin/v1/resources/" + encodeURIComponent(kind) + "/" + encodeURIComponent(name),
    { method: "PUT", body: JSON.stringify({ spec }) }
  );
}

export function deleteResource(kind: string, name: string): Promise<void> {
  return request<void>(
    "/admin/v1/resources/" + encodeURIComponent(kind) + "/" + encodeURIComponent(name),
    { method: "DELETE" }
  );
}

export function createProviderKey(body: NewProviderKey): Promise<Resource> {
  return request<Resource>("/admin/v1/provider-keys", {
    method: "POST",
    body: JSON.stringify(body),
  });
}

export function deleteProviderKey(name: string): Promise<void> {
  return request<void>("/admin/v1/provider-keys/" + encodeURIComponent(name), {
    method: "DELETE",
  });
}

export async function listApiKeys(): Promise<ApiKey[]> {
  const body = await request<{ data: ApiKey[] }>("/admin/v1/api-keys");
  return body.data;
}

export function createApiKey(body: NewApiKey): Promise<CreatedApiKey> {
  return request<CreatedApiKey>("/admin/v1/api-keys", {
    method: "POST",
    body: JSON.stringify(body),
  });
}

export function revokeApiKey(id: string): Promise<void> {
  return request<void>("/admin/v1/api-keys/" + encodeURIComponent(id), { method: "DELETE" });
}

export async function listUsage(limit: number, requestId?: string): Promise<UsageEvent[]> {
  const body = await request<{ data: UsageEvent[] }>("/admin/v1/usage?limit=" + limit +
    (requestId ? "&request_id=" + encodeURIComponent(requestId) : ""));
  return body.data;
}

export async function listChanges(limit: number): Promise<Change[]> {
  const body = await request<{ data: Change[] }>("/admin/v1/changes?limit=" + limit);
  return body.data;
}

export function getStatus(): Promise<Status> {
  return request<Status>("/admin/v1/status");
}

export async function getMetricsText(): Promise<string> {
  const response = await fetch("/admin/v1/metrics", { headers: authHeaders() });
  if (response.status === 401) {
    window.dispatchEvent(new Event(UNAUTHORIZED_EVENT));
  }
  if (!response.ok) {
    throw new ApiError(response.status, "error", "the metrics could not be read");
  }
  return response.text();
}

type SignalValues = Record<string, number | null>;

export interface TrendWindow {
  start: string;
  end: string;
  minutes: number;
  requests: number;
  complete: boolean;
  low_volume: boolean;
  values: SignalValues;
}

export interface WatchRule {
  signal: string;
  threshold: number;
  below: boolean;
  change: boolean;
}

export interface Incident {
  id: string;
  rule: WatchRule;
  opened: string;
  updated: string;
  recovered: string | null;
  acknowledged: boolean;
  muted: boolean;
  previous: number | null;
  current: number;
  observed: number;
  latest_observed: number;
  requests: number;
  revision: number;
  advice: string | null;
  advice_status: string;
}

export interface Monitoring {
  summary: { node: string; last_complete_minute_end: string | null };
  features: { scope: boolean; watch: boolean; window_minutes: number };
  trends: {
    window_minutes: number;
    current: TrendWindow;
    previous: TrendWindow;
    delta: SignalValues;
    requests_per_minute: Array<number | null>;
  };
  incidents: Incident[];
  rules: WatchRule[];
  min_requests: number;
  breaches: number;
  recoveries: number;
  explanations_requested: number;
}

export function getMonitoring(minutes: number) {
  return request<Monitoring>("/admin/v1/monitor?window_minutes=" + minutes);
}

export type IncidentAction = "acknowledge" | "mute" | "unmute";
export function updateIncident(id: string, action: IncidentAction) {
  return request<void>("/admin/v1/watch/" + encodeURIComponent(id) + "/" + action, {
    method: "POST",
  });
}

export type BudgetPeriod = "daily" | "weekly" | "monthly";
export interface Budget {
  name: string;
  spec: {
    scope: string;
    caller_key_ids: string[];
  } & Partial<Record<`${BudgetPeriod}_micros`, number | null>>;
  spent_nanos: Record<BudgetPeriod, number>;
}

export async function listBudgets(): Promise<Budget[]> {
  return (await request<{ data: Budget[] }>("/admin/v1/budgets")).data;
}
