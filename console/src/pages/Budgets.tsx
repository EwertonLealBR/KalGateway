import { useCallback, useEffect, useState, type FormEvent } from "react";
import {
  createResource,
  deleteResource,
  listApiKeys,
  listBudgets,
  replaceResource,
  type ApiKey,
  type Budget,
  type BudgetPeriod,
} from "../api";
import { errorMessage } from "../format";

const periods: BudgetPeriod[] = ["daily", "weekly", "monthly"];
const money = new Intl.NumberFormat("en-US", {
  style: "currency",
  currency: "USD",
  maximumFractionDigits: 9,
});

function micros(value: FormDataEntryValue | null) {
  if (!value) return undefined;
  if (typeof value !== "string" || !/^\d+(\.\d{1,6})?$/.test(value))
    throw Error("Use positive dollar amounts or zero with up to six decimal places.");
  const [whole, fraction = ""] = value.split(".");
  const result = Number(whole + fraction.padEnd(6, "0"));
  if (!Number.isSafeInteger(result)) throw Error("Choose a smaller spending limit.");
  return result;
}

function Meter({ budget, period }: { budget: Budget; period: BudgetPeriod }) {
  const cap = budget.spec[`${period}_micros`];
  const spent = budget.spent_nanos[period] / 1e9;
  const limit = cap == null ? null : cap / 1e6;
  const percent = limit === null ? 0 : limit === 0 ? 100 : Math.min(100, (spent / limit) * 100);
  return (
    <div className="budget-meter" data-full={percent >= 100}>
      <span>{period}</span>
      <strong>
        {money.format(spent)}{" "}
        <small>{limit === null ? "· No limit" : "of " + money.format(limit)}</small>
      </strong>
      {limit !== null && (
        <>
          <progress aria-label={budget.name + " " + period} max={100} value={percent} />
          <small>{percent >= 100 ? "Limit reached" : money.format(limit - spent) + " left"}</small>
        </>
      )}
    </div>
  );
}

export function Budgets() {
  const [budgets, setBudgets] = useState<Budget[]>([]);
  const [keys, setKeys] = useState<ApiKey[]>([]);
  const [form, setForm] = useState<Budget | "new" | null>(null);
  const [error, setError] = useState("");
  const [busy, setBusy] = useState(false);
  const [confirm, setConfirm] = useState("");
  const editing = form && form !== "new" ? form : null;
  const reload = useCallback(async () => {
    try {
      const [data, callers] = await Promise.all([listBudgets(), listApiKeys()]);
      setBudgets(data);
      setKeys(callers.filter((k) => !k.revoked_at));
      setError("");
    } catch (err) {
      setError(errorMessage(err));
    }
  }, []);
  useEffect(() => {
    void reload();
  }, [reload]);

  async function save(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    const data = new FormData(event.currentTarget);
    const name = String(data.get("name")).trim();
    setBusy(true);
    try {
      const spec = {
        scope: data.get("scope"),
        caller_key_ids: data.getAll("keys"),
        daily_micros: micros(data.get("daily")),
        weekly_micros: micros(data.get("weekly")),
        monthly_micros: micros(data.get("monthly")),
      };
      if (!name || !spec.caller_key_ids.length)
        throw Error("Enter a name and select at least one caller key.");
      if (periods.every((p) => spec[`${p}_micros`] === undefined))
        throw Error("Set at least one spending limit.");
      await (editing ? replaceResource : createResource)("budget", name, spec);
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
    try {
      await deleteResource("budget", name);
      setConfirm("");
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
          <h1>Budgets</h1>
          <p>
            Spending includes open reservations. Periods start at midnight UTC, with weeks starting
            on Monday.
          </p>
        </div>
        <div className="row">
          <button className="button" onClick={reload} disabled={busy}>
            Refresh
          </button>
          <button
            className="button primary"
            onClick={() => {
              setForm("new");
              setConfirm("");
            }}
            disabled={busy}
          >
            New budget
          </button>
        </div>
      </div>
      {error && (
        <div role="alert" className="banner error">
          {error}
        </div>
      )}
      {form && (
        <section className="card">
          <div className="card-head">
            <h2>{editing ? "Edit budget" : "New budget"}</h2>
          </div>
          <form className="card-body" key={editing?.name ?? ""} onSubmit={save}>
            <div className="budget-grid">
              <div className="field">
                <label htmlFor="budget-name">Name</label>
                <input
                  id="budget-name"
                  name="name"
                  readOnly={!!editing}
                  required
                  defaultValue={editing?.name}
                />
              </div>
              <div className="field">
                <label htmlFor="scope">Scope</label>
                <select id="scope" name="scope" defaultValue={editing?.spec.scope ?? "agent"}>
                  {["agent", "device", "user", "team"].map((scope) => (
                    <option key={scope}>{scope}</option>
                  ))}
                </select>
              </div>
            </div>
            <p>Enter limits in USD. Blank leaves a period uncapped. Zero blocks paid requests.</p>
            <div className="budget-grid">
              {periods.map((period) => {
                const amount = editing?.spec[`${period}_micros`];
                return (
                  <div className="field" key={period}>
                    <label htmlFor={period}>
                      {period[0].toUpperCase() + period.slice(1)} (USD)
                    </label>
                    <input
                      name={period}
                      id={period}
                      inputMode="decimal"
                      placeholder="No limit"
                      defaultValue={
                        amount == null ? "" : (amount / 1e6).toFixed(6).replace(/\.?0+$/, "")
                      }
                    />
                  </div>
                );
              })}
            </div>
            <h3>Caller keys</h3>
            <p className="hint">
              Selected keys share this budget. Each key must stay within every budget that applies
              to it.
            </p>
            {keys.length === 0 && (
              <p>
                <a href="#/caller-keys">Create a caller key</a> to assign this budget.
              </p>
            )}
            <div className="budget-grid">
              {keys.map((key) => (
                <label key={key.id} className="budget-key">
                  <input
                    type="checkbox"
                    name="keys"
                    value={key.id}
                    defaultChecked={editing?.spec.caller_key_ids.includes(key.id)}
                  />{" "}
                  {key.name} <small>{key.key_prefix}</small>
                </label>
              ))}
            </div>
            <div className="row">
              <button className="button primary" disabled={busy}>
                Save budget
              </button>
              <button
                type="button"
                className="button"
                onClick={() => {
                  setForm(null);
                  setError("");
                }}
              >
                Cancel
              </button>
            </div>
          </form>
        </section>
      )}
      {!form && !budgets.length && !error && (
        <div className="card">
          <div className="card-body">
            Create a budget to track and limit spending for a device, user, agent or team.
          </div>
        </div>
      )}
      {budgets.map((b) => (
        <section className="card" key={b.name}>
          <div className="card-head">
            <h2>{b.name}</h2>
            <span className="hint">
              {b.spec.scope} · {b.spec.caller_key_ids.length} caller{" "}
              {b.spec.caller_key_ids.length === 1 ? "key" : "keys"}
            </span>
            <div className="row">
              <button
                className="button"
                disabled={busy}
                onClick={() => {
                  setForm(b);
                  setConfirm("");
                }}
              >
                Edit
              </button>
              <button className="button" disabled={busy} onClick={() => setConfirm(b.name)}>
                Delete
              </button>
            </div>
          </div>
          {confirm === b.name && (
            <div className="card-body">
              <p>Remove this spending limit for all its keys?</p>
              <div className="row">
                <button className="button danger" disabled={busy} onClick={() => remove(b.name)}>
                  Confirm deletion
                </button>
                <button className="button" onClick={() => setConfirm("")}>
                  Cancel
                </button>
              </div>
            </div>
          )}
          <div className="card-body budget-grid">
            {periods.map((period) => (
              <Meter key={period} budget={b} period={period} />
            ))}
          </div>
        </section>
      ))}
    </>
  );
}
