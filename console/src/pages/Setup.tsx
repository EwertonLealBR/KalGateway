import { useState, type FormEvent } from "react";
import {
  createApiKey,
  createProviderKey,
  createResource,
  listApiKeys,
  listResources,
} from "../api";

interface Props {
  cancel: () => void;
  finish: (alias: string, key: string) => void;
}

export function Setup({ cancel, finish }: Props) {
  const [local, setLocal] = useState(true);
  const [url, setUrl] = useState("http://host.docker.internal:11434/v1");
  const [secret, setSecret] = useState("");
  const [alias, setAlias] = useState("my-model");
  const [upstream, setUpstream] = useState("llama3.2");
  const [rpm, setRpm] = useState("60");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");

  async function save(event: FormEvent) {
    event.preventDefault();
    if (busy) return;
    setBusy(true);
    setError("");
    const name = alias.trim();
    const provider = name + "-provider";
    const caller = name + "-caller";
    const policy = rpm ? name + "-limit" : null;
    const base = url.trim().replace(/\/+$/, "");
    try {
      const [providers, models, limits, keys] = await Promise.all([
        listResources("provider_key"),
        listResources("model"),
        listResources("limit_policy"),
        listApiKeys(),
      ]);
      const key = keys.find((k) => k.name === caller && !k.revoked_at);
      const existing = providers.find((p) => p.name === provider);
      const model = models.find((m) => m.name === name);
      const limit = limits.find((l) => l.name === policy);
      if (
        (existing &&
          (existing.spec.provider !== "openai_compatible" || existing.spec.base_url !== base)) ||
        (model &&
          (model.spec.provider_key !== provider ||
            model.spec.upstream_model !== upstream.trim())) ||
        (limit && limit.spec.requests_per_minute !== Number(rpm))
      ) {
        setError("Existing settings differ. Use another alias or review the saved resources.");
        return;
      }
      if (key) {
        if (
          !model ||
          !existing ||
          key.allowed_models.length !== 1 ||
          key.allowed_models[0] !== name ||
          key.allowed_mcp_servers.length ||
          key.allowed_a2a_agents.length ||
          key.limit_policy !== policy
        ) {
          setError("Caller name already in use. Choose another alias.");
          return;
        }
        finish(name, "");
        return;
      }
      if (!existing) {
        if (!local && (!secret.trim() || new URL(base).protocol !== "https:")) {
          setError("Enter an HTTPS provider URL and API key.");
          return;
        }
        await createProviderKey({
          name: provider,
          provider: "openai_compatible",
          api_key: local ? "ollama" : secret.trim(),
          base_url: base,
        });
        setSecret("");
      }
      if (!model)
        await createResource("model", name, {
          provider_key: provider,
          upstream_model: upstream.trim(),
        });
      if (policy && !limit)
        await createResource("limit_policy", policy, { requests_per_minute: Number(rpm) });
      const created = await createApiKey({
        name: caller,
        allowed_models: [name],
        allowed_a2a_agents: [],
        allowed_mcp_servers: [],
        limit_policy: policy,
      });
      finish(name, created.key);
    } catch {
      setError("Setup paused. Check your settings and retry to reuse the resources already saved.");
    } finally {
      setBusy(false);
    }
  }

  return (
    <form className="card" onSubmit={save} autoComplete="off">
      <div className="card-head">
        <h2>Connect a model</h2>
        <button type="button" className="button" disabled={busy} onClick={cancel}>
          Skip setup
        </button>
      </div>
      <fieldset disabled={busy} className="access-panel card-body play-grid">
        <section>
          <h3>01 · Provider</h3>
          <label className="field">
            Connection
            <select
              value={local ? "local" : "cloud"}
              onChange={(e) => {
                const offline = e.target.value === "local";
                setLocal(offline);
                setSecret("");
                setUrl(
                  offline ? "http://host.docker.internal:11434/v1" : "https://api.openai.com/v1",
                );
                setUpstream(offline ? "llama3.2" : "gpt-4o-mini");
              }}
            >
              <option value="local">Local Ollama</option>
              <option value="cloud">OpenAI-compatible cloud</option>
            </select>
          </label>
          <label className="field">
            Provider URL
            <input type="url" required value={url} onChange={(e) => setUrl(e.target.value)} />
          </label>
          {local ? (
            <p className="hint">
              Use an installed model. For a native gateway on the same host, use
              http://127.0.0.1:11434/v1.
            </p>
          ) : (
            <label className="field">
              Provider API key
              <input
                type="password"
                autoComplete="off"
                value={secret}
                onChange={(e) => setSecret(e.target.value)}
              />
            </label>
          )}
        </section>
        <section>
          <h3>02 · Model</h3>
          <label className="field">
            Upstream model
            <input required value={upstream} onChange={(e) => setUpstream(e.target.value)} />
          </label>
          <label className="field">
            Gateway alias
            <input
              required
              pattern="[a-zA-Z0-9_\-]+"
              value={alias}
              onChange={(e) => setAlias(e.target.value)}
            />
          </label>
        </section>
        <section>
          <h3>03 · Caller access</h3>
          <label className="field">
            Requests per minute
            <input
              type="number"
              min="1"
              placeholder="No limit"
              value={rpm}
              onChange={(e) => setRpm(e.target.value)}
            />
          </label>
          <p>Only {alias} · No tools or agents</p>
          <p className="hint">
            Matching resources are reused, including the saved provider key. No inference until you
            press Send.
          </p>
          <button type="submit" className="button primary">
            {busy ? "Saving…" : "Save and open playground"}
          </button>
        </section>
      </fieldset>
      {error && (
        <p className="card-body" role="alert">
          {error}
        </p>
      )}
    </form>
  );
}
