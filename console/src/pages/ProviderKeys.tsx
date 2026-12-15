import { useCallback, useEffect, useState, type FormEvent } from "react";

import { createProviderKey, deleteProviderKey, listResources, type Resource } from "../api";
import { errorMessage, specText } from "../format";

const PROVIDERS = [
  { id: "openai", label: "OpenAI" },
  { id: "anthropic", label: "Anthropic" },
  { id: "gemini", label: "Google Gemini" },
  { id: "vertex_ai", label: "Google Vertex AI" },
  { id: "azure_openai", label: "Azure OpenAI" },
  { id: "bedrock", label: "AWS Bedrock" },
  { id: "ollama", label: "Ollama" },
  { id: "openai_compatible", label: "OpenAI-compatible" },
];

interface FormState {
  name: string;
  provider: string;
  baseUrl: string;
  apiKey: string;
}

function headerCount(spec: Record<string, unknown>): string {
  const headers = spec.headers;
  if (headers === null || typeof headers !== "object") {
    return "0";
  }
  return String(Object.keys(headers).length);
}

export function ProviderKeys() {
  const [keys, setKeys] = useState<Resource[]>([]);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);
  const [notice, setNotice] = useState<string | null>(null);
  const [form, setForm] = useState<FormState | null>(null);
  const [busy, setBusy] = useState(false);
  const [confirming, setConfirming] = useState<string | null>(null);

  const reload = useCallback(async () => {
    setLoading(true);
    try {
      setKeys(await listResources("provider_key"));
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
    setForm({ name: "", provider: "openai", baseUrl: "", apiKey: "" });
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
    if (form.apiKey.trim().length === 0) {
      setError("The upstream API key is required.");
      return;
    }
    if (form.provider === "openai_compatible" && form.baseUrl.trim().length === 0) {
      setError("An OpenAI-compatible key needs a base URL.");
      return;
    }

    if (["azure_openai", "vertex_ai", "bedrock"].includes(form.provider) && !form.baseUrl.trim()) {
      setError("Enter the provider base URL.");
      return;
    }
    setBusy(true);
    setError(null);
    try {
      const baseUrl = form.baseUrl.trim();
      await createProviderKey({
        name,
        provider: form.provider,
        api_key: form.apiKey.trim(),
        ...(baseUrl.length > 0 ? { base_url: baseUrl } : {}),
      });
      setNotice("Stored " + name + ". The secret is sealed and never shown again.");
      setForm(null);
      await reload();
    } catch (err) {
      setError(errorMessage(err));
    } finally {
      setBusy(false);
    }
  }

  async function remove(name: string) {
    setBusy(true);
    setError(null);
    try {
      await deleteProviderKey(name);
      setConfirming(null);
      setNotice("Deleted " + name + ".");
      await reload();
    } catch (err) {
      setError(errorMessage(err));
    } finally {
      setBusy(false);
    }
  }

  return (
    <>
      <div className="page-head">
        <div>
          <h1>Provider keys</h1>
          <p>
            Upstream credentials. The secret is sealed with the master key before it reaches the
            database and is never returned by the control API.
          </p>
        </div>
        <button className="button primary" onClick={openNew}>
          New provider key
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

      {form !== null && (
        <section className="card">
          <div className="card-head">
            <h2>New provider key</h2>
          </div>
          <div className="card-body">
            <form onSubmit={save}>
              <div className="field">
                <label htmlFor="provider-key-name">Name</label>
                <input
                  id="provider-key-name"
                  value={form.name}
                  onChange={(event) => setForm({ ...form, name: event.target.value })}
                />
                <span className="hint">Models name this key in their provider_key field.</span>
              </div>
              <div className="field">
                <label htmlFor="provider-key-provider">Provider</label>
                <select
                  id="provider-key-provider"
                  value={form.provider}
                  onChange={(event) => setForm({ ...form, provider: event.target.value })}
                >
                  {PROVIDERS.map((provider) => (
                    <option key={provider.id} value={provider.id}>
                      {provider.label}
                    </option>
                  ))}
                </select>
              </div>
              <div className="field">
                <label htmlFor="provider-key-base-url">Base URL</label>
                <input
                  id="provider-key-base-url"
                  value={form.baseUrl}
                  placeholder={
                    form.provider === "openai_compatible"
                      ? "https://my-endpoint.example/v1"
                      : "the provider default"
                  }
                  onChange={(event) => setForm({ ...form, baseUrl: event.target.value })}
                />
                <span className="hint">
                  {form.provider === "azure_openai"
                    ? "Use the resource URL ending in /openai/v1 and its API key."
                    : form.provider === "vertex_ai"
                    ? "Use the project URL ending in /publishers/google and a Google OAuth access token."
                    : form.provider === "bedrock"
                    ? "Use the regional Bedrock Runtime URL and a Bedrock API key."
                    : form.provider === "ollama"
                    ? "Defaults to http://127.0.0.1:11434. Enter - for no authentication."
                    : form.provider === "openai_compatible"
                    ? "Enter the provider base URL including /v1."
                    : "Leave blank for the provider default."}
                </span>
              </div>
              <div className="field">
                <label htmlFor="provider-key-secret">API key</label>
                <input
                  id="provider-key-secret"
                  type="password"
                  autoComplete="off"
                  value={form.apiKey}
                  onChange={(event) => setForm({ ...form, apiKey: event.target.value })}
                />
              </div>
              <div className="row">
                <button className="button primary" type="submit" disabled={busy}>
                  {busy ? "Saving…" : "Save provider key"}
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
          <h2>Provider keys</h2>
          <span className="mono">{keys.length}</span>
        </div>
        <div className="card-body flush">
          {keys.length === 0 ? (
            <div className="empty">{loading ? "Loading…" : "No provider keys yet."}</div>
          ) : (
            <table>
              <thead>
                <tr>
                  <th>Name</th>
                  <th>Provider</th>
                  <th>Base URL</th>
                  <th>Headers</th>
                  <th>Actions</th>
                </tr>
              </thead>
              <tbody>
                {keys.map((key) => (
                  <tr key={key.id}>
                    <td className="mono">{key.name}</td>
                    <td>{specText(key.spec, "provider")}</td>
                    <td className="mono">{specText(key.spec, "base_url")}</td>
                    <td className="mono">{headerCount(key.spec)}</td>
                    <td>
                      <div className="row">
                        {confirming === key.name ? (
                          <>
                            <button
                              className="button danger"
                              onClick={() => void remove(key.name)}
                              disabled={busy}
                            >
                              Confirm delete
                            </button>
                            <button className="button" onClick={() => setConfirming(null)}>
                              Cancel
                            </button>
                          </>
                        ) : (
                          <button className="button danger" onClick={() => setConfirming(key.name)}>
                            Delete
                          </button>
                        )}
                      </div>
                    </td>
                  </tr>
                ))}
              </tbody>
            </table>
          )}
        </div>
      </section>
    </>
  );
}
