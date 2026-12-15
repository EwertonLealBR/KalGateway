import { formatNumber } from "../format";
import { total, type Sample } from "../metrics";

const glyphs = {
  requests: "M2 12h5l3-8 4 16 3-8h5",
  tokens: "M12 2 2 7l10 5 10-5-10-5ZM2 12l10 5 10-5M2 17l10 5 10-5",
  cache: "M21 10a9 9 0 1 0-2 8M21 4v6h-6M8 12l3 3 5-6",
  cost: "M12 2v20M17 6H9a3 3 0 0 0 0 6h6a3 3 0 0 1 0 6H7",
  monitor: "M3 4h18v13H3zM8 21h8M12 17v4M6 11h3l2-4 2 7 2-3h3",
};

export function Glyph({ name }: { name: keyof typeof glyphs }) {
  return (
    <svg
      width="19"
      height="19"
      viewBox="0 0 24 24"
      aria-hidden="true"
      fill="none"
      stroke="currentColor"
      strokeWidth="1.7"
      strokeLinecap="round"
      strokeLinejoin="round"
    >
      <path d={glyphs[name]} />
    </svg>
  );
}

export interface Reading {
  count: number;
  at: number;
  rates: number[];
}

export function recordRate(last: Reading | null, count: number, at: number): Reading {
  if (!last || count < last.count || at <= last.at) return { count, at, rates: [] };
  const rate = (1000 * (count - last.count)) / (at - last.at);
  return { count, at, rates: [...last.rates.slice(-29), rate] };
}

function Outcomes({ samples }: { samples: Sample[] }) {
  const groups = [
    { name: "2xx", color: "var(--ki-success)", count: 0 },
    { name: "4xx", color: "var(--ki-warning)", count: 0 },
    { name: "5xx", color: "var(--ki-danger)", count: 0 },
    { name: "Other", color: "var(--ki-stone)", count: 0 },
  ];
  for (const s of samples) {
    if (s.name !== "kalgateway_requests_total") continue;
    const group = groups.find((g) => g.name[0] === s.labels.status?.[0]) ?? groups[3];
    group.count += s.value;
  }
  const sum = groups.reduce((n, g) => n + g.count, 0);
  const parts = groups.map((g, i) => {
    const before = groups.slice(0, i).reduce((n, prev) => n + prev.count, 0);
    return g.color + " " + (100 * before) / sum + "% " + (100 * (before + g.count)) / sum + "%";
  });
  return (
    <div className="outcomes">
      <div
        className="ring"
        style={{ background: sum ? "conic-gradient(" + parts.join(",") + ")" : "var(--ki-fog)" }}
      >
        <span>
          {sum ? formatNumber((100 * groups[0].count) / sum) + "%" : "—"}
          <small>2xx</small>
        </span>
      </div>
      <dl>
        {groups
          .filter((g) => g.name !== "Other" || g.count)
          .map((g) => (
            <div key={g.name}>
              <dt>
                <i style={{ background: g.color }} />
                {g.name}
              </dt>
              <dd>{formatNumber(g.count)}</dd>
            </div>
          ))}
      </dl>
    </div>
  );
}

export function TrafficCharts({
  samples,
  reading,
}: {
  samples: Sample[] | null;
  reading: Reading | null;
}) {
  const rates = reading?.rates ?? [];
  const peak = Math.max(...rates, 0.001);
  const value = (name: string) =>
    samples?.some((s) => s.name === name) ? formatNumber(total(samples, name)) : "—";
  return (
    <section className="signals card" aria-label="Traffic analysis">
      <div>
        <h2>
          Request outcomes <small>Since startup</small>
        </h2>
        {samples ? <Outcomes samples={samples} /> : <p>Metrics unavailable</p>}
      </div>
      <div>
        <h2>
          Request rate <small>Between refreshes</small>
        </h2>
        <div className="trend">
          <strong>
            {rates.length ? formatNumber(rates[rates.length - 1]) : "—"} <small>req/s</small>
          </strong>
          {rates.length > 0 ? (
            <div
              className="spark"
              role="img"
              aria-label={
                "Requests per second, oldest to newest, " + rates.map(formatNumber).join(", ")
              }
            >
              {rates.map((v, i) => (
                <span
                  key={i}
                  style={{ height: (100 * v) / peak + "%" }}
                  title={formatNumber(v) + " req/s"}
                />
              ))}
            </div>
          ) : (
            <small>{samples ? "Refresh again to measure" : "Metrics unavailable"}</small>
          )}
        </div>
        <div className="totals">
          Since startup · {value("kalgateway_failovers_total")} failovers ·{" "}
          {value("kalgateway_rate_limited_total")} rate limited
        </div>
      </div>
    </section>
  );
}
