import { useCallback, useEffect, useState } from "react";

import {
  getMetricsText,
  getStatus,
  listChanges,
  listUsage,
  type Change,
  type Status,
  type UsageEvent,
} from "../api";
import { errorMessage, formatCost, formatNumber, formatText, formatTime } from "../format";
import { parseMetrics, total, type Sample } from "../metrics";

import { WatchPanel } from "./WatchPanel";
import { Glyph, TrafficCharts, recordRate, type Reading } from "./TrafficCharts";

interface Snapshot {
  reading: Reading | null;
  status: Status | null;
  samples: Sample[] | null;
  usage: UsageEvent[] | null;
  changes: Change[] | null;
  updated: Date;
}

function Word({ state, label }: { state: "ok" | "warn" | "bad"; label: string }) {
  return <span className={"status " + state}>{label}</span>;
}

function Traffic({ samples, usage }: Pick<Snapshot, "samples" | "usage">) {
  const series = samples ?? [];
  const requests = total(series, "kalgateway_requests_total");
  const failed = series
    .filter((s) => s.name === "kalgateway_requests_total" && Number(s.labels.status) >= 400)
    .reduce((sum, s) => sum + s.value, 0);
  const hits = total(series, "kalgateway_cache_hits_total");
  const misses = total(series, "kalgateway_cache_misses_total");
  const tokens = total(series, "kalgateway_tokens_total");
  const priced = usage?.filter((event) => event.cost_micros !== null) ?? [];
  const recentCost = priced.reduce((sum, event) => sum + (event.cost_micros ?? 0), 0);
  return (
    <section className="figures" aria-label="Traffic">
      <div className="figure">
        <Glyph name="requests" />
        <div className="label">Requests</div>
        <div className="value">{samples ? formatNumber(requests) : "—"}</div>
        <div className="note">
          {samples ? formatNumber(failed) + " answered 4xx or 5xx" : "Metrics unavailable"}
        </div>
      </div>
      <div className="figure">
        <Glyph name="tokens" />
        <div className="label">Tokens</div>
        <div className="value">{samples ? formatNumber(tokens) : "—"}</div>
        <div className="note">Reported by upstreams</div>
      </div>
      <div className="figure">
        <Glyph name="cache" />
        <div className="label">Cache hit rate</div>
        <div className="value">
          {hits + misses ? Math.round((hits / (hits + misses)) * 100) + "%" : "—"}
        </div>
        <div className="note">
          {samples
            ? formatNumber(hits) + " hits, " + formatNumber(misses) + " misses"
            : "Metrics unavailable"}
        </div>
      </div>
      <div className="figure">
        <Glyph name="cost" />
        <div className="label">
          {usage?.length
            ? "Cost of last " + usage.length + (usage.length === 1 ? " call" : " calls")
            : "Cost of recent calls"}
        </div>
        <div className="value">{priced.length ? formatCost(recentCost) : "—"}</div>
        <div className="note">{usage ? "Priced models only" : "Usage unavailable"}</div>
      </div>
    </section>
  );
}

function Gateway({ status }: { status: Status }) {
  const { runtime, store, usage, snapshot, proxy } = status;
  const resources = Object.entries(snapshot.resources).filter(([, n]) => n > 0);
  const steps = [
    { done: runtime.provider_keys > 0, href: "#/provider-keys", label: "Connect a provider" },
    { done: runtime.models > 0, href: "#/models", label: "Add a model" },
    { done: runtime.caller_keys > 0, href: "#/caller-keys", label: "Create a caller key" },
  ];
  return (
    <section className="card">
      <div className="card-head">
        <h2>Gateway</h2>
        <Word
          state={!status.ready ? "bad" : !store.healthy ? "warn" : "ok"}
          label={
            !status.ready ? "Not ready" : !store.healthy ? "Serving saved configuration" : "Ready"
          }
        />
      </div>
      <div className="card-body stack">
        {(!store.healthy || runtime.revision !== snapshot.revision) && (
          <div className="banner warning">
            Configuration may be stale. The active revision is {runtime.revision}.
          </div>
        )}
        {runtime.warnings.length > 0 && (
          <div className="banner warning">{runtime.warnings.join(" · ")}</div>
        )}
        {usage.dropped > 0 && (
          <div className="banner warning">
            Usage history is incomplete. Check store connectivity and write capacity.
          </div>
        )}
        <dl className="facts">
          <div>
            <dt>Store</dt>
            <dd>
              <Word
                state={store.healthy ? "ok" : "bad"}
                label={store.healthy ? "Healthy" : "Unreachable"}
              />
            </dd>
          </div>
          <div>
            <dt>Active revision</dt>
            <dd>{runtime.revision}</dd>
          </div>
          <div>
            <dt>Usage events</dt>
            <dd>
              {usage.recording
                ? formatNumber(usage.written) +
                  " written, " +
                  formatNumber(usage.dropped) +
                  " dropped"
                : "Recording off"}
            </dd>
          </div>
          <div>
            <dt>Usage journal</dt>
            <dd>
              {usage.journal_pending == null
                ? "Off"
                : formatNumber(usage.journal_pending) + " pending"}
            </dd>
          </div>
          <div>
            <dt>Cached answers</dt>
            <dd>{formatNumber(runtime.cached_answers)}</dd>
          </div>
          {proxy && (
            <>
              <div>
                <dt>Active requests</dt>
                <dd>
                  {proxy.max_in_flight === null
                    ? "Uncapped"
                    : proxy.in_flight + " / " + proxy.max_in_flight}
                  {proxy.max_in_flight !== null && (
                    <meter
                      aria-label="Proxy slots in use"
                      min={0}
                      max={proxy.max_in_flight}
                      value={proxy.in_flight ?? 0}
                    />
                  )}
                </dd>
              </div>
              <div>
                <dt>Overload refusals</dt>
                <dd>{formatNumber(proxy.overloaded)}</dd>
              </div>
              {proxy.upstreams && proxy.upstreams.providers > 0 && (
                <>
                  <div>
                    <dt>Provider slots</dt>
                    <dd>
                      {proxy.upstreams.active} / {proxy.upstreams.limit}
                      <meter
                        aria-label="Provider slots in use"
                        min={0}
                        max={Math.max(proxy.upstreams.limit, proxy.upstreams.active)}
                        value={proxy.upstreams.active}
                      />
                    </dd>
                  </div>
                  <div>
                    <dt>Provider queue</dt>
                    <dd>
                      {formatNumber(proxy.upstreams.waiting)} waiting ·{" "}
                      {formatNumber(proxy.upstreams.refused)} refused
                    </dd>
                  </div>
                  <div>
                    <dt>Capacity changes</dt>
                    <dd>
                      {formatNumber(proxy.upstreams.increases)} up ·{" "}
                      {formatNumber(proxy.upstreams.decreases)} down
                    </dd>
                  </div>
                  <div>
                    <dt>Provider 429s</dt>
                    <dd>{formatNumber(proxy.upstreams.throttled)}</dd>
                  </div>
                </>
              )}
              {proxy.access_logs_dropped ? (
                <div>
                  <dt>Access logs dropped</dt>
                  <dd>{formatNumber(proxy.access_logs_dropped)}</dd>
                </div>
              ) : null}
              <div>
                <dt>Request limit</dt>
                <dd>
                  {proxy.max_body_bytes % 1024 === 0
                    ? formatNumber(proxy.max_body_bytes / 1024) + " KiB"
                    : formatNumber(proxy.max_body_bytes) + " bytes"}
                </dd>
              </div>
              <div>
                <dt>Rate windows</dt>
                <dd>{proxy.persistent_limits ? "Shared store" : "In memory"}</dd>
              </div>
              {proxy.max_response_bytes && (
                <div>
                  <dt>Buffered response limit</dt>
                  <dd>{formatNumber(proxy.max_response_bytes)} bytes</dd>
                </div>
              )}
              <div>
                <dt>Read timeout</dt>
                <dd>
                  {proxy.read_timeout_ms === null
                    ? "Off"
                    : formatNumber(proxy.read_timeout_ms / 1000) + " s"}
                </dd>
              </div>
            </>
          )}
        </dl>
        {status.ready && store.healthy && steps.some((step) => !step.done) && (
          <div className="setup">
            <strong>Set up model access</strong>
            {steps.map(({ href, done, label }, i) => (
              <a href={href} key={href}>
                <span>{done ? "✓" : i + 1}</span>
                {label}
              </a>
            ))}
          </div>
        )}
        <details className="details">
          <summary>Configuration details</summary>
          <dl className="facts">
            <div>
              <dt>Version</dt>
              <dd>{status.version}</dd>
            </div>
            <div>
              <dt>Schema version</dt>
              <dd>{store.healthy && store.schema_version ? store.schema_version : "—"}</dd>
            </div>
            <div>
              <dt>Snapshot revision</dt>
              <dd>{snapshot.revision}</dd>
            </div>
            <div>
              <dt>Loaded at</dt>
              <dd>{formatTime(snapshot.loaded_at)}</dd>
            </div>
          </dl>
          <p>
            {resources.map(([kind, count]) => kind + " " + count).join(" · ") ||
              "No resources configured."}
          </p>
        </details>
      </div>
    </section>
  );
}

function Latency({ usage }: { usage: UsageEvent[] }) {
  const [selected, select] = useState<string>();
  const calls = usage.filter((event) => event.latency_ms !== null).reverse();
  if (calls.length < 2) return null;
  const values = calls.map((event) => event.latency_ms as number).sort((a, b) => a - b);
  const point = calls.find((e) => e.id === selected) ?? calls[calls.length - 1];
  const max = values[values.length - 1];
  const mid = Math.floor(values.length / 2);
  const median = (values[mid] + values[values.length - 1 - mid]) / 2;
  return (
    <div className="latency">
      <div>
        <strong>Latency</strong>
        <br />
        {formatNumber(median)} ms median · {formatNumber(max)} ms max
      </div>
      <div
        className="bars"
        role="group"
        aria-label={
          "Latency in milliseconds, oldest to newest, " + calls.map((e) => e.latency_ms).join(", ")
        }
      >
        {calls.map((event) => (
          <button
            type="button"
            key={event.id}
            aria-pressed={point.id === event.id}
            aria-label={
              formatText(event.model) + " · " + event.latency_ms + " ms · " + formatTime(event.at)
            }
            onFocus={() => select(event.id)}
            onMouseEnter={() => select(event.id)}
            onClick={() => select(event.id)}
          >
            <span style={{ height: ((event.latency_ms ?? 0) / Math.max(1, max)) * 100 + "%" }} />
          </button>
        ))}
      </div>
      <output>
        {formatText(point.model)} · {point.latency_ms} ms · {formatText(point.status)}
        <br />
        {formatTime(point.at)}
      </output>
    </div>
  );
}

export function Overview() {
  const [data, setData] = useState<Snapshot | null>(null);
  const [loading, setLoading] = useState(true);
  const [monitor, setMonitor] = useState(false);
  const [auto, setAuto] = useState(false);
  const [error, setError] = useState<string | null>(null);

  const load = useCallback(async () => {
    setLoading(true);
    const [status, metrics, usage, changes] = await Promise.allSettled([
      getStatus(),
      getMetricsText(),
      listUsage(25),
      listChanges(10),
    ]);
    setError(status.status === "rejected" ? errorMessage(status.reason) : null);
    const samples = metrics.status === "fulfilled" ? parseMetrics(metrics.value) : null;
    const now = performance.now();
    const updated = new Date();
    setData((previous) => ({
      reading: samples
        ? recordRate(previous?.reading ?? null, total(samples, "kalgateway_requests_total"), now)
        : null,
      status: status.status === "fulfilled" ? status.value : null,
      samples,
      usage: usage.status === "fulfilled" ? usage.value : null,
      changes: changes.status === "fulfilled" ? changes.value : null,
      updated,
    }));
    setLoading(false);
  }, []);

  useEffect(() => {
    void load();
  }, [load]);

  useEffect(() => {
    if (!monitor) return;
    const exit = (e: KeyboardEvent) => {
      if (e.key === "Escape") setMonitor(false);
    };
    window.addEventListener("keydown", exit);
    return () => window.removeEventListener("keydown", exit);
  }, [monitor]);

  useEffect(() => {
    if ((!auto && !monitor) || loading) return;
    const refresh = () => {
      if (!document.hidden) void load();
    };
    const timer = window.setInterval(refresh, 15000);
    document.addEventListener("visibilitychange", refresh);
    return () => {
      window.clearInterval(timer);
      document.removeEventListener("visibilitychange", refresh);
    };
  }, [auto, monitor, loading, load]);

  const { status, usage, changes } = data ?? {};
  return (
    <>
      <div className={monitor ? "page-head monitoring" : "page-head"}>
        <div>
          <h1>{monitor ? "KalGateway monitor" : "Overview"}</h1>
          <p>Traffic since startup{data && " · Checked " + data.updated.toLocaleTimeString()}</p>
        </div>
        <div className="row refresh">
          <label>
            <input
              type="checkbox"
              checked={auto || monitor}
              disabled={monitor}
              onChange={(e) => setAuto(e.target.checked)}
            />{" "}
            Every 15s
          </label>
          <button
            className="button monitor-toggle"
            aria-pressed={monitor}
            onClick={() => setMonitor(!monitor)}
          >
            <Glyph name="monitor" />
            {monitor ? "Exit monitor" : "Monitor"}
          </button>
          <button className="button" onClick={() => void load()} disabled={loading}>
            {loading ? "Refreshing…" : "Refresh"}
          </button>
        </div>
      </div>
      {error !== null && (
        <div className="banner error" role="alert">
          Gateway status unavailable. {error}
        </div>
      )}
      {data && status?.monitoring && (
        <WatchPanel
          readOnly={status.identity?.role === "viewer"}
          updated={data.updated}
          initialMinutes={status.monitoring.window_minutes}
        />
      )}
      {data && <Traffic samples={data.samples} usage={data.usage} />}
      {status && <Gateway status={status} />}
      {data && <TrafficCharts samples={data.samples} reading={data.reading} />}
      {data && (
        <section className="card">
          <div className="card-head">
            <h2>Recent usage</h2>
            {usage?.length ? <span className="mono">Last {usage.length} recorded</span> : null}
          </div>
          {usage && <Latency usage={usage} />}
          <div className="card-body flush">
            {usage == null ? (
              <div className="empty">Usage unavailable.</div>
            ) : usage.length === 0 ? (
              <div className="empty">No calls have been recorded yet.</div>
            ) : (
              <table>
                <thead>
                  <tr>
                    <th>Time</th>
                    <th>Model</th>
                    <th>Provider</th>
                    <th>Tokens in / out</th>
                    <th>Cost</th>
                    <th>Status</th>
                    <th>Latency</th>
                  </tr>
                </thead>
                <tbody>
                  {usage.map((event) => (
                    <tr key={event.id}>
                      <td>{formatTime(event.at)}</td>
                      <td className="mono">{formatText(event.model)}</td>
                      <td>{formatText(event.provider)}</td>
                      <td className="mono">
                        {formatText(
                          event.input_tokens === null ? null : String(event.input_tokens)
                        )}
                        {" / "}
                        {formatText(
                          event.output_tokens === null ? null : String(event.output_tokens)
                        )}
                      </td>
                      <td className="mono">{formatCost(event.cost_micros)}</td>
                      <td>
                        <span
                          className={
                            "response-code " +
                            (Number(event.status) >= 400 || event.status === "error"
                              ? "failed"
                              : "")
                          }
                        >
                          {formatText(event.status)}
                        </span>
                      </td>
                      <td className="mono">
                        {event.latency_ms === null ? "—" : event.latency_ms + " ms"}
                      </td>
                    </tr>
                  ))}
                </tbody>
              </table>
            )}
          </div>
        </section>
      )}

      {data && (
        <section className="card">
          <div className="card-head">
            <h2>Recent changes</h2>
          </div>
          <div className="card-body flush">
            {changes == null ? (
              <div className="empty">Change history unavailable.</div>
            ) : changes.length === 0 ? (
              <div className="empty">Nothing has been written through the control API yet.</div>
            ) : (
              <table>
                <thead>
                  <tr>
                    <th>Revision</th>
                    <th>Kind</th>
                    <th>Operation</th>
                    <th>Actor</th>
                    <th>At</th>
                  </tr>
                </thead>
                <tbody>
                  {changes.map((change) => (
                    <tr key={change.revision}>
                      <td className="mono">{change.revision}</td>
                      <td className="mono">{change.kind}</td>
                      <td>{change.op}</td>
                      <td>{change.actor}</td>
                      <td>{formatTime(change.at)}</td>
                    </tr>
                  ))}
                </tbody>
              </table>
            )}
          </div>
        </section>
      )}
    </>
  );
}
