import { render, screen, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { expect, it } from "vitest";
import { gateway, json, status } from "../test/server";
import { Overview } from "./Overview";

const features = { scope: true, watch: true, window_minutes: 5 };
const time = "2026-12-15T05:00:00Z";
const rule = { signal: "server_error_pct", threshold: 5, below: false, change: false };
const incident = {
  id: "one",
  rule,
  opened: time,
  updated: time,
  recovered: null,
  previous: 0.4,
  current: 6,
  observed: 6,
  latest_observed: 6,
  requests: 500,
  revision: 8,
  advice: "Inspect the upstream.",
  advice_status: "available",
  acknowledged: false,
  muted: false,
};

function snapshot(minutes: number) {
  const current = {
    start: time,
    end: time,
    minutes: 5,
    requests: 500,
    complete: minutes === 5,
    low_volume: false,
    values: { server_error_pct: 6 },
  };
  return {
    features,
    summary: { node: "plant-1", last_complete_minute_end: time },
    trends: {
      current,
      previous: { ...current, values: { server_error_pct: 0.4 } },
      window_minutes: minutes,
      delta: { server_error_pct: minutes === 5 ? 5.6 : null },
      requests_per_minute: [30, 100, 150, 120, 100],
    },
    rules: [rule],
    incidents: [incident],
    min_requests: 20,
    breaches: 2,
    recoveries: 2,
    explanations_requested: 1,
  };
}

it("keeps the rule window fixed while comparing trends and triaging an incident", async () => {
  const user = userEvent.setup();
  const state = gateway({ status: { ...status, monitoring: features } }, ({ url, method }) => {
    if (url.startsWith("/admin/v1/monitor?")) return json(snapshot(Number(url.split("=")[1])));
    if (method === "POST" && url === "/admin/v1/watch/one/acknowledge") {
      incident.acknowledged = true;
      return new Response(null, { status: 204 });
    }
    if (method === "POST" && url === "/admin/v1/watch/one/mute") {
      incident.muted = true;
      return new Response(null, { status: 204 });
    }
    return null;
  });
  render(<Overview />);
  const panel = within(await screen.findByRole("region", { name: "Gateway monitoring" }));
  expect(await panel.findByText("Model suggestion")).toBeInTheDocument();
  expect(panel.getByText(/0.4% → 6%/)).toBeInTheDocument();
  await user.click(panel.getByText(/Compare rolling windows/));
  expect(panel.getByText("+5.6 pp")).toBeInTheDocument();
  await user.click(panel.getByRole("button", { name: "15m" }));
  expect(await panel.findByText(/Incomplete window/)).toBeInTheDocument();
  expect(panel.getByText(/5m rules/)).toBeInTheDocument();
  await user.click(panel.getByRole("button", { name: "Acknowledge" }));
  expect(await panel.findByText("Acknowledged")).toBeInTheDocument();
  await user.click(panel.getByRole("button", { name: "Mute this incident" }));
  expect(await panel.findByText(/Muted and recovered incidents/)).toBeInTheDocument();
  expect(state.calls.filter((c) => c.method === "POST")).toHaveLength(2);
});

it("keeps other status information visible if Watch is unavailable", async () => {
  gateway({ status: { ...status, monitoring: features } }, ({ url }) =>
    url.startsWith("/admin/v1/monitor?") ? json({ error: { message: "retry" } }, 503) : null
  );
  render(<Overview />);
  expect(await screen.findByRole("alert")).toHaveTextContent("Monitoring unavailable");
  expect(screen.getByText("Ready")).toBeInTheDocument();
});
