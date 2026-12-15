import { useCallback, useEffect, useState, type FormEvent } from "react";

import {
  createApiKey,
  listApiKeys,
  listResources,
  revokeApiKey,
  type ApiKey,
  type CreatedApiKey,
} from "../api";
import { errorMessage, formatList, formatText, formatTime } from "../format";

interface FormState {
  name: string;
  allowed: string[];
  mcpServers: string[];
  a2aAgents: string[];
  limitPolicy: string;
  expiresAt: string;
}

function state(key: ApiKey): { kind: "ok" | "warn" | "bad"; label: string } {
  if (key.revoked_at !== null) {
    return { kind: "bad", label: "Revoked" };
  }
  if (key.expires_at !== null && new Date(key.expires_at).getTime() < Date.now()) {
    return { kind: "warn", label: "Expired" };
  }
  return { kind: "ok", label: "Active" };
}

function access(names: string[]) {
  if (!names.length) return "none";
  return names.includes("*") ? "all" : formatList(names);
}

function toggle(list: string[], name: string): string[] {
  if (name === "*") return list.includes("*") ? [] : ["*"];
  if (list.includes("*")) return [name];
  return list.includes(name) ? list.filter((item) => item !== name) : [...list, name];
}

function Choices({
  label,
  names,
  selected,
  empty,
  onToggle,
}: {
  label: string;
  names: string[];
  selected: string[];
  empty: string;
  onToggle: (name: string) => void;
}) {
  return (
    <div className="field">
      <label>{label}</label>
      <label className="choice">
        <input type="checkbox" checked={selected.includes("*")} onChange={() => onToggle("*")} />
        Allow all current and future {label.replace(/^Allowed /, "")}
      </label>
      {names.length === 0 ? (
        <span className="hint">{empty}</span>
      ) : (
        <div className="choices">
          {names.map((name) => (
            <label className="choice" key={name}>
              <input
                type="checkbox"
                checked={selected.includes(name)}
                onChange={() => onToggle(name)}
              />
              {name}
            </label>
          ))}
        </div>
      )}
      <span className="hint">No selection denies access.</span>
    </div>
  );
}

export function CallerKeys() {
  const [keys, setKeys] = useState<ApiKey[]>([]);
  const [models, setModels] = useState<string[]>([]);
  const [servers, setServers] = useState<string[]>([]);
  const [agents, setAgents] = useState<string[]>([]);
  const [policies, setPolicies] = useState<string[]>([]);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);
  const [notice, setNotice] = useState<string | null>(null);
  const [form, setForm] = useState<FormState | null>(null);
  const [created, setCreated] = useState<CreatedApiKey | null>(null);
  const [copied, setCopied] = useState(false);
  const [busy, setBusy] = useState(false);
  const [confirming, setConfirming] = useState<string | null>(null);

  const reload = useCallback(async () => {
    setLoading(true);
    try {
      const [
        apiKeys,
        modelResources,
        routeResources,
        serverResources,
        agentResources,
        policyResources,
      ] = await Promise.all([
        listApiKeys(),
        listResources("model"),
        listResources("routing_model"),
        listResources("mcp_server"),
        listResources("a2a_agent"),
        listResources("limit_policy"),
      ]);
      setKeys(apiKeys);
      setModels([...modelResources, ...routeResources].map((resource) => resource.name).sort());
      setServers(serverResources.map((resource) => resource.name).sort());
      setAgents(agentResources.map((resource) => resource.name).sort());
      setPolicies(policyResources.map((resource) => resource.name).sort());
      setError(null);
    } catch (err) {
      setError(errorMessage(err));
    } finally {
      setLoading(false);
    }
  }, []);

  useEffect(() => {
    void reload();
  }, [reload]);

  function openNew() {
    setNotice(null);
    setError(null);
    setCreated(null);
    setForm({
      name: "",
      allowed: [],
      mcpServers: [],
      a2aAgents: [],
      limitPolicy: "",
      expiresAt: "",
    });
  }

  async function save(event: FormEvent) {
    event.preventDefault();
    if (form === null) {
      return;
    }
    const name = form.name.trim();
    if (name.length === 0) {
      setError("The name is required.");
      return;
    }

    setBusy(true);
    setError(null);
    try {
      const record = await createApiKey({
        name,
        allowed_models: form.allowed,
        allowed_mcp_servers: form.mcpServers,
        allowed_a2a_agents: form.a2aAgents,
        limit_policy: form.limitPolicy.length > 0 ? form.limitPolicy : null,
        expires_at: form.expiresAt.trim().length > 0 ? form.expiresAt.trim() : null,
      });
      setCreated(record);
      setCopied(false);
      setNotice("Created " + name + ".");
      setForm(null);
      await reload();
    } catch (err) {
      setError(errorMessage(err));
    } finally {
      setBusy(false);
    }
  }

  async function revoke(id: string) {
    setBusy(true);
    setError(null);
    try {
      await revokeApiKey(id);
      setConfirming(null);
      setNotice("Revoked the key.");
      await reload();
    } catch (err) {
      setError(errorMessage(err));
    } finally {
      setBusy(false);
    }
  }

  async function copy() {
    if (created === null) {
      return;
    }
    try {
      await navigator.clipboard.writeText(created.key);
      setCopied(true);
    } catch {
      setCopied(false);
    }
  }

  return (
    <>
      <div className="page-head">
        <div>
          <h1>Caller keys</h1>
          <p>
            Credentials clients send to the proxy. Only the hash is stored; the plaintext is shown
            once, when the key is created.
          </p>
        </div>
        <button className="button primary" onClick={openNew}>
          New caller key
        </button>
      </div>

      {error !== null && (
        <div className="banner error" role="alert">
          <span className="word">Error.</span> {error}
        </div>
      )}
      {notice !== null && (
        <div className="banner success">
          <span className="word">Done.</span> {notice}
        </div>
      )}

      {created !== null && (
        <section className="card">
          <div className="card-head">
            <h2>Copy the key for {created.name}</h2>
          </div>
          <div className="card-body">
            <p style={{ margin: 0 }}>
              This is the only time the key is shown. The gateway keeps its hash.
            </p>
            <div className="key-reveal">{created.key}</div>
            <div className="row" style={{ marginTop: "var(--ki-space-4)" }}>
              <button className="button primary" onClick={() => void copy()}>
                Copy key
              </button>
              <button className="button" onClick={() => setCreated(null)}>
                Hide
              </button>
              <span className="mono">{copied ? "Copied." : "Not copied yet."}</span>
            </div>
          </div>
        </section>
      )}

      {form !== null && (
        <section className="card">
          <div className="card-head">
            <h2>New caller key</h2>
          </div>
          <div className="card-body">
            <form onSubmit={save}>
              <div className="field">
                <label htmlFor="caller-key-name">Name</label>
                <input
                  id="caller-key-name"
                  value={form.name}
                  onChange={(event) => setForm({ ...form, name: event.target.value })}
                />
              </div>
              <Choices
                label="Allowed models"
                names={models}
                selected={form.allowed}
                empty="No models exist yet."
                onToggle={(model) => setForm({ ...form, allowed: toggle(form.allowed, model) })}
              />
              <Choices
                label="Allowed MCP servers"
                names={servers}
                selected={form.mcpServers}
                empty="No MCP servers exist yet."
                onToggle={(server) =>
                  setForm({ ...form, mcpServers: toggle(form.mcpServers, server) })
                }
              />
              <Choices
                label="Allowed A2A agents"
                names={agents}
                selected={form.a2aAgents}
                empty="No A2A agents exist yet."
                onToggle={(agent) => setForm({ ...form, a2aAgents: toggle(form.a2aAgents, agent) })}
              />
              <div className="field">
                <label htmlFor="caller-key-policy">Limit policy</label>
                <select
                  id="caller-key-policy"
                  value={form.limitPolicy}
                  onChange={(event) => setForm({ ...form, limitPolicy: event.target.value })}
                >
                  <option value="">No limit</option>
                  {policies.map((policy) => (
                    <option key={policy} value={policy}>
                      {policy}
                    </option>
                  ))}
                </select>
              </div>
              <div className="field">
                <label htmlFor="caller-key-expiry">Expires at</label>
                <input
                  id="caller-key-expiry"
                  value={form.expiresAt}
                  placeholder="2027-01-01T00:00:00Z"
                  onChange={(event) => setForm({ ...form, expiresAt: event.target.value })}
                />
                <span className="hint">An RFC 3339 timestamp, or empty for no expiry.</span>
              </div>
              <div className="row">
                <button className="button primary" type="submit" disabled={busy}>
                  {busy ? "Saving…" : "Create caller key"}
                </button>
                <button
                  className="button"
                  type="button"
                  onClick={() => setForm(null)}
                  disabled={busy}
                >
                  Cancel
                </button>
              </div>
            </form>
          </div>
        </section>
      )}

      <section className="card">
        <div className="card-head">
          <h2>Caller keys</h2>
          <span className="mono">{keys.length}</span>
        </div>
        <div className="card-body flush">
          {keys.length === 0 ? (
            <div className="empty">{loading ? "Loading…" : "No caller keys yet."}</div>
          ) : (
            <table>
              <thead>
                <tr>
                  <th>Name</th>
                  <th>Prefix</th>
                  <th>Allowed models</th>
                  <th>Allowed MCP servers</th>
                  <th>Allowed A2A agents</th>
                  <th>Limit policy</th>
                  <th>Expires</th>
                  <th>State</th>
                  <th>Actions</th>
                </tr>
              </thead>
              <tbody>
                {keys.map((key) => {
                  const current = state(key);
                  return (
                    <tr key={key.id}>
                      <td className="mono">{key.name}</td>
                      <td className="mono">{key.key_prefix}</td>
                      <td>{access(key.allowed_models)}</td>
                      <td>{access(key.allowed_mcp_servers)}</td>
                      <td>{access(key.allowed_a2a_agents)}</td>
                      <td className="mono">{formatText(key.limit_policy)}</td>
                      <td>{formatTime(key.expires_at)}</td>
                      <td>
                        <span className={"status " + current.kind}>{current.label}</span>
                      </td>
                      <td>
                        {key.revoked_at === null && (
                          <div className="row">
                            {confirming === key.id ? (
                              <>
                                <button
                                  className="button danger"
                                  onClick={() => void revoke(key.id)}
                                  disabled={busy}
                                >
                                  Confirm revoke
                                </button>
                                <button className="button" onClick={() => setConfirming(null)}>
                                  Cancel
                                </button>
                              </>
                            ) : (
                              <button
                                className="button danger"
                                onClick={() => setConfirming(key.id)}
                              >
                                Revoke
                              </button>
                            )}
                          </div>
                        )}
                      </td>
                    </tr>
                  );
                })}
              </tbody>
            </table>
          )}
        </div>
      </section>
    </>
  );
}
