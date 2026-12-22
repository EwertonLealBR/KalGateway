import { useEffect, useRef, useState, type FormEvent } from "react";
import { listResources, listUsage, type UsageEvent } from "../api";
import { Setup } from "./Setup";
import { readChat } from "./chat";
import "./playground.css";

function elapsed(ms?: number) {
  return ms === undefined ? "Unavailable" : Math.round(ms) + " ms";
}

export function Playground() {
  const [setup, setSetup] = useState(false);
  const [models, setModels] = useState<string[]>([]);
  const [model, setModel] = useState("");
  const [key, setKey] = useState("");
  const [notice, setNotice] = useState("");
  const [prompt, setPrompt] = useState("Hello");
  const [stream, setStream] = useState(true);
  const [limit, setLimit] = useState(128);
  const [busy, setBusy] = useState(false);
  const [output, setOutput] = useState("");
  const [first, setFirst] = useState<number>();
  const [total, setTotal] = useState<number>();
  const [usage, setUsage] = useState<Partial<UsageEvent>>({});
  const [status, setStatus] = useState("Ready");
  const pending = useRef<AbortController | null>(null);

  useEffect(() => {
    let active = true;
    void listResources("model")
      .then((items) => {
        if (!active) return;
        setModels(items.map((m) => m.name));
        setModel(items[0]?.name ?? "");
        setSetup(!items.length);
      })
      .catch(() => {
        if (active) setStatus("Could not load models.");
      });
    return () => {
      active = false;
      pending.current?.abort();
      pending.current = null;
    };
  }, []);

  async function lookup(id: string, controller: AbortController) {
    for (const delay of [100, 300, 800, 1500]) {
      await new Promise((resolve) => setTimeout(resolve, delay));
      if (pending.current !== controller) return;
      const event = (await listUsage(1, id).catch(() => [])).find((e) => e.request_id === id);
      if (event && pending.current === controller) {
        setUsage((prev) => ({
          cost_micros: event.cost_micros,
          input_tokens: event.input_tokens ?? prev.input_tokens,
          output_tokens: event.output_tokens ?? prev.output_tokens,
        }));
        return;
      }
    }
  }

  async function send(e: FormEvent) {
    e.preventDefault();
    if (busy || !key.trim() || !model || !prompt.trim()) return;
    const controller = new AbortController();
    pending.current = controller;
    setBusy(true);
    setOutput("");
    setStatus("Waiting for response…");
    setFirst(undefined);
    setTotal(undefined);
    setUsage({});
    let received = false;
    let id: string | null = null;
    const start = performance.now();
    try {
      const response = await fetch("/console-api/v1/chat/completions", {
        method: "POST",
        signal: controller.signal,
        credentials: "omit",
        redirect: "error",
        headers: { Authorization: "Bearer " + key.trim(), "Content-Type": "application/json" },
        body: JSON.stringify({
          model,
          messages: [{ role: "user", content: prompt }],
          max_tokens: limit,
          stream,
          ...(stream && { stream_options: { include_usage: true } }),
        }),
      });
      id = response.headers.get("x-kalgateway-request-id");
      await readChat(response, stream, (chunk) => {
        const text = chunk.choices?.[0]?.delta?.content ?? chunk.choices?.[0]?.message?.content;
        if (typeof text === "string" && text.length) {
          if (!received && stream) {
            setFirst(performance.now() - start);
            setStatus("Streaming…");
          }
          received = true;
          setOutput((old) => old + text);
        }
        if (chunk.usage)
          setUsage({
            input_tokens: chunk.usage.prompt_tokens,
            output_tokens: chunk.usage.completion_tokens,
          });
      });
      setStatus(received ? "Complete" : "No text returned");
    } catch (error) {
      setStatus(
        controller.signal.aborted
          ? "Stopped"
          : error instanceof Error && error.constructor === Error
            ? error.message
            : "Connection or response error.",
      );
    } finally {
      setTotal(performance.now() - start);
      setBusy(false);
      if (id) void lookup(id, controller);
    }
  }

  // A static payload avoids copying prompts, keys or shell syntax from user input.
  const example =
    'curl http://127.0.0.1:8080/v1/chat/completions -H "Authorization: Bearer $KALGATEWAY_KEY" ' +
    '-H "Content-Type: application/json" -d \'' +
    JSON.stringify({
      model,
      max_tokens: limit,
      messages: [{ role: "user", content: "Hello" }],
      stream,
    }).replaceAll("'", "\\u0027") +
    "'";
  return (
    <>
      <div className="page-head">
        <h1>Playground</h1>
        {!setup && (
          <button className="button" disabled={busy} onClick={() => setSetup(true)}>
            Connect model
          </button>
        )}
      </div>
      {setup ? (
        <Setup
          cancel={() => setSetup(false)}
          finish={(name, created) => {
            setModels((old) => [...new Set([...old, name])]);
            setModel(name);
            setKey(created);
            setNotice(
              created
                ? "Save this caller key before leaving. You can only retrieve it now."
                : "Existing caller found. Paste its saved key or issue another under Caller keys.",
            );
            setSetup(false);
          }}
        />
      ) : (
        <>
          <div className="play-grid">
            <form className="card" onSubmit={send} autoComplete="off">
              <div className="card-head">
                <h2>Request</h2>
              </div>
              <fieldset className="card-body access-panel play-fields" disabled={busy}>
                <label className="field">
                  Model
                  <select required value={model} onChange={(e) => setModel(e.target.value)}>
                    {models.map((name) => (
                      <option key={name}>{name}</option>
                    ))}
                  </select>
                </label>
                <label className="field">
                  Caller key
                  <input
                    required
                    type="password"
                    autoComplete="off"
                    value={key}
                    placeholder="Scoped to this model"
                    onChange={(e) => {
                      setKey(e.target.value);
                      setNotice("");
                    }}
                  />
                </label>
                {notice && (
                  <div className="hint">
                    {notice}{" "}
                    {key && (
                      <button
                        type="button"
                        className="button"
                        onClick={() =>
                          void navigator.clipboard
                            .writeText(key)
                            .then(() =>
                              setNotice("Caller key copied. Clear your clipboard after saving."),
                            )
                            .catch(() =>
                              setNotice(
                                "Clipboard blocked. Select the caller key and copy manually.",
                              ),
                            )
                        }
                      >
                        Copy caller key
                      </button>
                    )}
                  </div>
                )}
                <label className="field">
                  Prompt
                  <textarea
                    required
                    rows={4}
                    value={prompt}
                    onChange={(e) => setPrompt(e.target.value)}
                  />
                </label>
                <div className="play-grid">
                  <label className="field">
                    Max output tokens
                    <input
                      required
                      type="number"
                      min={1}
                      value={limit || ""}
                      onChange={(e) => setLimit(Number(e.target.value))}
                    />
                  </label>
                  <label className="refresh">
                    <input
                      type="checkbox"
                      checked={stream}
                      onChange={(e) => setStream(e.target.checked)}
                    />{" "}
                    Stream
                  </label>
                </div>
              </fieldset>
              <div className="card-body">
                {busy ? (
                  <button
                    key="stop"
                    className="button danger"
                    type="button"
                    onClick={() => pending.current?.abort()}
                  >
                    Stop
                  </button>
                ) : (
                  <button
                    key="send"
                    className="button primary"
                    disabled={!key.trim() || !model || !prompt.trim()}
                  >
                    Send
                  </button>
                )}
                <span className="hint"> Provider charges may apply.</span>
              </div>
            </form>
            <div className="card play-answer">
              <div className="card-head">
                <h2>Response</h2>
                <span role="status">{status}</span>
              </div>
              <div className="card-body play-output">
                {output || "Your answer will appear here."}
              </div>
              <dl className="play-stats">
                <div>
                  <dt>First content</dt>
                  <dd>{elapsed(first)}</dd>
                </div>
                <div>
                  <dt>Total time</dt>
                  <dd>{elapsed(total)}</dd>
                </div>
                <div>
                  <dt>Tokens in / out</dt>
                  <dd>
                    {usage.input_tokens ?? "—"} / {usage.output_tokens ?? "—"}
                  </dd>
                </div>
                <div>
                  <dt>Estimated cost</dt>
                  <dd>
                    {usage.cost_micros == null
                      ? "Unavailable"
                      : "$" + (usage.cost_micros / 1e6).toFixed(6)}
                  </dd>
                </div>
              </dl>
              <p className="hint card-body">
                — means unavailable. Cost requires model pricing and recorded usage.
              </p>
            </div>
          </div>
          {model && (
            <details className="card card-body">
              <summary>Example request · Docker defaults</summary>
              <p>
                Set KALGATEWAY_KEY to your caller key. Adjust the API port for your installation.
              </p>
              <pre className="play-output">{example}</pre>
              <button
                className="button"
                onClick={() =>
                  void navigator.clipboard
                    .writeText(example)
                    .then(() => setStatus("Example copied"))
                    .catch(() => setStatus("Select the example to copy manually."))
                }
              >
                Copy curl
              </button>
            </details>
          )}
        </>
      )}
    </>
  );
}
