import { useEffect, useState } from "react";

import {
  getMonitoring,
  updateIncident,
  type Incident,
  type IncidentAction,
  type Monitoring,
  type WatchRule,
} from "../api";
import { errorMessage, formatCost, formatNumber, formatTime } from "../format";
import { Glyph } from "./TrafficCharts";

const signals: Record<string, string> = {
  requests_per_second: "Requests/s",
  server_error_pct: "5xx responses",
  client_error_pct: "4xx responses",
  p95_ms: "p95 latency",
  failovers: "Failovers",
  rate_limited: "Rate limited",
  overloaded: "Overload refusals",
  upstream_busy: "Provider slots busy",
  upstream_throttled: "Provider 429s",
  cache_hit_pct: "Cache hit rate",
  tokens: "Reported tokens",
  cost_micros: "Priced cost",
  dropped: "Usage dropped",
  missing_minutes: "Missing minutes",
  recording_off: "Recording off",
};

function measure(signal: string, value: number | null, delta = false) {
  if (value == null) return "—";
  const sign = delta && value > 0 ? "+" : "";
  if (signal === "cost_micros") return sign + (value < 0 ? "−" : "") + formatCost(Math.abs(value));
  const unit = signal.endsWith("_pct") ? (delta ? " pp" : "%") : signal === "p95_ms" ? " ms" : "";
  return sign + formatNumber(value) + unit;
}

function condition(rule: WatchRule) {
  return (
    (rule.change ? "Change in " : "") +
    signals[rule.signal] +
    (rule.below ? " < " : " > ") +
    measure(rule.signal, rule.threshold, rule.change)
  );
}

function IncidentRow({
  item,
  busy,
  onAction,
}: {
  item: Incident;
  busy: boolean;
  onAction: (id: string, action: IncidentAction) => void;
}) {
  const signal = item.rule.signal;
  return (
    <article className={"incident" + (item.recovered || item.muted ? " quiet" : "")}>
      <div className="incident-top">
        <strong>{condition(item.rule)}</strong>
        <span>
          {item.recovered
            ? "Recovered"
            : item.muted
            ? "Muted"
            : item.acknowledged
            ? "Acknowledged"
            : "Open"}
        </span>
      </div>
      <div>
        At opening · {item.previous !== null && <>{measure(signal, item.previous)} → </>}
        {measure(signal, item.current)} · {formatNumber(item.requests)} requests · Revision{" "}
        {item.revision}
      </div>
      <small>
        {formatTime(item.opened)} · Latest {measure(signal, item.latest_observed, item.rule.change)}{" "}
        at {formatTime(item.updated)}
      </small>
      {item.advice ? (
        <p>
          <strong>Model suggestion</strong> · {item.advice}
        </p>
      ) : (
        !["off", "private"].includes(item.advice_status) && (
          <p>Model explanation · {item.advice_status.replaceAll("_", " ")}</p>
        )
      )}
      {!item.recovered && (
        <div className="row">
          {!item.acknowledged && (
            <button
              className="button"
              disabled={busy}
              onClick={() => onAction(item.id, "acknowledge")}
            >
              Acknowledge
            </button>
          )}
          <button
            className="button"
            disabled={busy}
            onClick={() => onAction(item.id, item.muted ? "unmute" : "mute")}
          >
            {item.muted ? "Unmute" : "Mute this incident"}
          </button>
        </div>
      )}
    </article>
  );
}

export function WatchPanel({
  updated,
  initialMinutes,
  readOnly = false,
}: {
  updated: Date;
  initialMinutes: number;
  readOnly?: boolean;
}) {
  const [minutes, setMinutes] = useState(initialMinutes);
  const [data, setData] = useState<Monitoring>();
  const [error, setError] = useState<string>();
  const [busy, setBusy] = useState(false);
  const [reload, setReload] = useState(0);
  useEffect(() => {
    let stale = false;
    getMonitoring(minutes)
      .then((value) => {
        if (!stale) {
          setData(value);
          setError(undefined);
        }
      })
      .catch((err) => {
        if (!stale) {
          setData(undefined);
          setError(errorMessage(err));
        }
      });
    return () => {
      stale = true;
    };
  }, [minutes, updated, reload]);
  async function action(id: string, op: IncidentAction) {
    setBusy(true);
    try {
      await updateIncident(id, op);
      setReload((n) => n + 1);
    } catch (err) {
      setError(errorMessage(err));
    } finally {
      setBusy(false);
    }
  }
  const current = data?.trends.current;
  const series = data?.trends.requests_per_minute ?? [];
  const max = Math.max(1, ...series.map((n) => n ?? 0));
  const open = data?.incidents.filter((i) => !i.recovered && !i.muted) ?? [];
  const history = data?.incidents.filter((i) => i.recovered || i.muted) ?? [];
  return (
    <section className="card watch-panel" aria-label="Gateway monitoring">
      <div className="card-head">
        <h2>
          <Glyph name="monitor" /> {data?.features.watch ? "AI Gateway Watch" : "Gateway trends"}
        </h2>
        <div className="periods" role="group" aria-label="Comparison window">
          {[5, 15, 60].map((n) => (
            <button key={n} aria-pressed={minutes === n} onClick={() => setMinutes(n)}>
              {n}m
            </button>
          ))}
        </div>
      </div>
      {error && (
        <div className="banner error" role="alert">
          Monitoring unavailable. {error}
        </div>
      )}
      {data && current && data.trends.window_minutes === minutes ? (
        <div className="card-body stack">
          <div className="watch-summary">
            <div>
              <strong>{data.summary.node}</strong> ·{" "}
              {data.features.scope ? "Scope MCP enabled" : "Local monitoring"}
              {data.features.watch && (
                <>
                  {" "}
                  · {open.length} open · {data.features.window_minutes}m rules
                </>
              )}
              <div>
                {current.minutes}/{minutes} minutes recorded ·{" "}
                {current.minutes ? formatNumber(current.requests) : "—"} requests
                {current.complete && current.low_volume ? " · Low volume" : ""}
                {!current.complete
                  ? " · Incomplete window"
                  : !data.trends.previous.complete
                  ? " · Collecting previous window"
                  : ""}
              </div>
            </div>
            <div className="minute-plot">
              <small>Requests per minute · oldest first</small>
              <div
                className="minute-chart"
                role="img"
                aria-label={
                  "Requests per minute, oldest first, " +
                  series.map((n) => n ?? "missing").join(", ")
                }
              >
                {series.map((n, i) => (
                  <span
                    key={i}
                    className={n === null ? "gap" : ""}
                    style={{ height: n === null ? "100%" : Math.max(3, (100 * n) / max) + "%" }}
                    title={n === null ? "Missing" : n + " requests"}
                  />
                ))}
              </div>
            </div>
          </div>
          {open.map((i) => (
            <IncidentRow key={i.id} item={i} busy={busy || readOnly} onAction={action} />
          ))}
          {history.length > 0 && (
            <details className="details">
              <summary>Muted and recovered incidents ({history.length})</summary>
              {history.map((i) => (
                <IncidentRow key={i.id} item={i} busy={busy || readOnly} onAction={action} />
              ))}
            </details>
          )}
          <details className="details">
            <summary>Compare rolling windows · {minutes} minutes each</summary>
            <p>
              Through {formatTime(current.end)} · Previous coverage {data.trends.previous.minutes}/
              {minutes} min. Only complete windows show changes. Latency uses histogram upper
              bounds. Percentage changes are in points.
            </p>
            <div className="card-body flush">
              <table>
                <thead>
                  <tr>
                    <th>Signal</th>
                    <th>Previous</th>
                    <th>Current</th>
                    <th>Change</th>
                  </tr>
                </thead>
                <tbody>
                  {Object.entries(signals)
                    .filter(([key]) => key !== "recording_off")
                    .map(([key, label]) => (
                      <tr key={key}>
                        <td>{label}</td>
                        <td>{measure(key, data.trends.previous.values[key])}</td>
                        <td>{measure(key, current.values[key])}</td>
                        <td>{measure(key, data.trends.delta[key], true)}</td>
                      </tr>
                    ))}
                </tbody>
              </table>
            </div>
          </details>
          {data.features.watch && (
            <details className="details">
              <summary>
                Watch rules · {data.rules.length} {data.rules.length === 1 ? "signal" : "signals"}
              </summary>
              <p>
                Evaluated every minute over {data.features.window_minutes}m. Requires{" "}
                {data.breaches} consecutive {data.breaches === 1 ? "breach" : "breaches"} to open
                and {data.recoveries} clear {data.recoveries === 1 ? "reading" : "readings"} to
                recover. Volume threshold {data.min_requests}. Model calls reserved since startup ·{" "}
                {data.explanations_requested}.
              </p>
              <ul>
                {data.rules.map((rule) => (
                  <li key={rule.signal}>{condition(rule)}</li>
                ))}
              </ul>
            </details>
          )}
        </div>
      ) : (
        !error && <div className="empty">Loading gateway trends…</div>
      )}
    </section>
  );
}
