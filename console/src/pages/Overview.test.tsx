import { render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { describe, expect, it } from "vitest";

import { change, gateway, json, status, stubFetch, usageEvent } from "../test/server";
import { recordRate } from "./TrafficCharts";
import { Overview } from "./Overview";

describe("Overview", () => {
  it("shows the traffic figures, the gateway card and both tables", async () => {
    gateway({ usage: [usageEvent], changes: [change] });
    render(<Overview />);

    const traffic = await screen.findByRole("region", { name: "Traffic" });
    await waitFor(() => expect(within(traffic).getByText("5")).toBeInTheDocument());
    expect(within(traffic).getByText("1 answered 4xx or 5xx")).toBeInTheDocument();
    expect(within(traffic).getByText("15")).toBeInTheDocument();
    expect(within(traffic).getByText("50%")).toBeInTheDocument();
    expect(within(traffic).getByText("2 hits, 2 misses")).toBeInTheDocument();
    expect(within(traffic).getByText("Cost of last 1 call")).toBeInTheDocument();

    const gatewayCard = screen.getByRole("heading", { name: "Gateway" }).closest("section");
    expect(gatewayCard).not.toBeNull();
    expect(within(gatewayCard as HTMLElement).getByText("Ready")).toBeInTheDocument();
    expect(within(gatewayCard as HTMLElement).getByText("Healthy")).toBeInTheDocument();
    expect(within(gatewayCard as HTMLElement).getByText("0.1.0")).toBeInTheDocument();
    expect(
      within(gatewayCard as HTMLElement).getByText("model 2 · provider_key 1")
    ).toBeInTheDocument();
    expect(
      within(gatewayCard as HTMLElement).getByText("10 written, 0 dropped")
    ).toBeInTheDocument();

    const usageTable = screen.getByRole("heading", { name: "Recent usage" }).closest("section");
    const usageCells = within(usageTable as HTMLElement)
      .getAllByRole("cell")
      .map((cell) => cell.textContent);
    expect(usageCells).toEqual([
      expect.any(String),
      "gpt-4o-mini",
      "openai",
      "10 / 5",
      "$0.001234",
      "200",
      "120 ms",
    ]);

    const changeTable = screen.getByRole("heading", { name: "Recent changes" }).closest("section");
    const changeCells = within(changeTable as HTMLElement)
      .getAllByRole("cell")
      .map((cell) => cell.textContent);
    expect(changeCells).toEqual(["1", "model", "create", "admin-api", expect.any(String)]);

    expect(screen.getByRole("button", { name: "Refresh" })).toBeEnabled();
  });

  it("says what is empty rather than showing blank tables", async () => {
    gateway({ usage: [], changes: [] });
    render(<Overview />);

    expect(await screen.findByText("No calls have been recorded yet.")).toBeInTheDocument();
    expect(
      screen.getByText("Nothing has been written through the control API yet.")
    ).toBeInTheDocument();
    expect(screen.getByText("Cost of recent calls")).toBeInTheDocument();
  });

  it("survives a metrics endpoint that fails", async () => {
    gateway({ usage: [usageEvent], changes: [] }, (call) =>
      call.url === "/admin/v1/metrics" ? json({ error: { code: "x", message: "no" } }, 500) : null
    );
    render(<Overview />);

    const traffic = await screen.findByRole("region", { name: "Traffic" });
    expect(within(traffic).getAllByText("—")).toHaveLength(3);
    expect(within(traffic).getAllByText("Metrics unavailable")).toHaveLength(2);
    expect(within(traffic).queryByText("0 hits, 0 misses")).not.toBeInTheDocument();
    expect(screen.queryByRole("alert")).not.toBeInTheDocument();
  });

  it("shows the error when the status call fails", async () => {
    stubFetch((url) =>
      url === "/admin/v1/status"
        ? json({ error: { code: "unavailable", message: "the store is unreachable" } }, 503)
        : json({ data: [] })
    );
    render(<Overview />);

    expect(await screen.findByRole("alert")).toHaveTextContent("the store is unreachable");
    await waitFor(() => expect(screen.getByRole("button", { name: "Refresh" })).toBeEnabled());
  });

  it("shows the runtime warnings and an unhealthy store", async () => {
    gateway({
      status: {
        ...status,
        ready: false,
        store: { healthy: false, schema_version: 4 },
        runtime: { ...status.runtime, warnings: ["model demo has no provider key"] },
      },
    });
    render(<Overview />);

    expect(await screen.findByText("Not ready")).toBeInTheDocument();
    expect(screen.getByText("Unreachable")).toBeInTheDocument();
    expect(screen.getByText(/model demo has no provider key/)).toBeInTheDocument();
  });

  it("keeps live health visible when history is unreachable", async () => {
    gateway(
      {
        status: {
          ...status,
          store: { healthy: false, schema_version: 0 },
          proxy: {
            max_in_flight: 8,
            in_flight: 3,
            overloaded: 12,
            upstreams: {
              providers: 2,
              active: 4,
              limit: 9,
              waiting: 1,
              refused: 6,
              increases: 3,
              decreases: 2,
              throttled: 42,
            },
            max_body_bytes: 1048576,
            read_timeout_ms: 60000,
          },
          usage: { ...status.usage, dropped: 3 },
        },
      },
      ({ url }) => (url.includes("/usage?") || url.includes("/changes?") ? json({}, 503) : null)
    );
    render(<Overview />);
    expect(await screen.findByText("Serving saved configuration")).toBeInTheDocument();
    expect(screen.getByText("3 / 8")).toBeInTheDocument();
    expect(screen.getByLabelText("Provider slots in use")).toHaveAttribute("value", "4");
    expect(screen.getByText("1 waiting · 6 refused")).toBeInTheDocument();
    expect(screen.getByText("12")).toBeInTheDocument();
    expect(screen.getByText(/Usage history is incomplete/)).toBeInTheDocument();
    expect(screen.getByText("Usage unavailable.")).toBeInTheDocument();
    expect(screen.getByText("Change history unavailable.")).toBeInTheDocument();
    expect(screen.queryByText("No calls have been recorded yet.")).not.toBeInTheDocument();
  });

  it("links to provisioning and plots observed latencies only", async () => {
    gateway({
      status: {
        ...status,
        runtime: { ...status.runtime, models: 0, caller_keys: 0, provider_keys: 0 },
      },
      usage: [
        usageEvent,
        { ...usageEvent, id: "u2", latency_ms: null },
        { ...usageEvent, id: "u3", latency_ms: 80 },
      ],
    });
    render(<Overview />);
    expect(await screen.findByRole("link", { name: /Connect a provider/ })).toHaveAttribute(
      "href",
      "#/provider-keys"
    );
    expect(screen.getByRole("group", { name: /oldest to newest, 80, 120/ })).toBeInTheDocument();
    expect(screen.getByText(/100 ms median/)).toBeInTheDocument();
    await userEvent.click(screen.getByRole("button", { name: /gpt-4o-mini · 80 ms/ }));
    expect(screen.getByRole("status")).toHaveTextContent("80 ms · 200");
    expect(screen.getByRole("checkbox")).not.toBeChecked();
  });

  it("clears the rate on counter resets and bounds the sample window", () => {
    let reading = recordRate(null, 12, 500);
    expect(reading.rates).toEqual([]);
    reading = recordRate(reading, 17, 2500);
    expect(reading.rates).toEqual([2.5]);
    for (let i = 1; i <= 45; i++) reading = recordRate(reading, 17 + i, 2500 + i * 1000);
    expect(reading.rates).toEqual(Array(30).fill(1));
    expect(recordRate(reading, 1, 49000).rates).toEqual([]);
  });

  it("shows outcomes and restores manual refresh when leaving monitor mode", async () => {
    gateway({});
    render(<Overview />);
    expect(await screen.findByText("80%")).toBeInTheDocument();
    expect(screen.getByText("Refresh again to measure")).toBeInTheDocument();
    await userEvent.click(screen.getByRole("button", { name: "Monitor" }));
    expect(screen.getByRole("checkbox")).toBeChecked();
    expect(screen.getByRole("checkbox")).toBeDisabled();
    await userEvent.keyboard("{Escape}");
    expect(screen.getByRole("checkbox")).not.toBeChecked();
  });

  it("reloads everything when Refresh is pressed", async () => {
    const state = gateway({ usage: [usageEvent], changes: [] });
    render(<Overview />);

    await screen.findByRole("region", { name: "Traffic" });
    await waitFor(() => expect(state.calls.length).toBeGreaterThanOrEqual(4));

    const before = state.calls.length;
    await userEvent.click(screen.getByRole("button", { name: "Refresh" }));

    await waitFor(() => expect(state.calls.length).toBeGreaterThan(before));
  });
});
