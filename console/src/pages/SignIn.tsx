import { useState, type FormEvent } from "react";

import { ApiError, getStatus, setToken } from "../api";

export function SignIn({ onSignedIn }: { onSignedIn: (token: string) => void }) {
  const [value, setValue] = useState("");
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);

  async function submit(event: FormEvent) {
    event.preventDefault();
    const token = value.trim();
    if (token.length === 0) {
      setError("Enter your control token.");
      return;
    }
    setBusy(true);
    setError(null);
    setToken(token);
    try {
      await getStatus();
      onSignedIn(token);
    } catch (err) {
      setToken(null);
      setError(
        err instanceof ApiError && err.status === 401
          ? "The gateway refused that token."
          : "The gateway could not be reached."
      );
    } finally {
      setBusy(false);
    }
  }

  return (
    <div className="signin">
      <div className="card">
        <div className="card-body">
          <div className="brand">
            <img src="/console/mark.svg" alt="" />
            <span>KalGateway</span>
          </div>
          <h1>Gateway console</h1>
          <p>Sign in to manage models, access and traffic.</p>
          <form onSubmit={submit}>
            <div className="field">
              <label htmlFor="admin-token">Control token</label>
              <input
                id="admin-token"
                type="password"
                autoComplete="off"
                aria-describedby="token-hint"
                value={value}
                onChange={(event) => setValue(event.target.value)}
              />
              <span id="token-hint" className="hint">
                Use your personal control token or the configured administrator token. It stays in
                this tab.
              </span>
            </div>
            {error !== null && (
              <div className="banner error" role="alert">
                <span className="word">Error.</span> {error}
              </div>
            )}
            <div className="row">
              <button className="button primary" type="submit" disabled={busy}>
                {busy ? "Signing in…" : "Sign in"}
              </button>
            </div>
          </form>
        </div>
      </div>
    </div>
  );
}
