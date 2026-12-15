import { fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { describe, expect, it, vi } from "vitest";

import { KIND_PAGES } from "../kinds";
import { gateway, json, resource } from "../test/server";
import { Resources } from "./Resources";

const SPECS: Record<string, Record<string, unknown>> = {
  models: {
    provider_key: "openai-main",
    upstream_model: "gpt-4o-mini",
    pricing: { input_micros_per_1k: 150, output_micros_per_1k: 600 },
    guardrails: ["pii"],
    cache_policy: "short",
  },
  routing: {
    strategy: "weighted_round_robin",
    targets: [{ model: "a" }, { model: "b", weight: 3 }],
    retries: 2,
    cooldown_ms: 30000,
  },
  limits: { requests_per_minute: 60, tokens_per_minute: 100000 },
  guardrails: {
    mode: "block",
    input: [{ name: "email", matcher: "email", action: "redact" }],
    output: [],
    plugins: ["presidio"],
  },
  plugins: {
    engine: "llm_guard",
    url: "http://127.0.0.1:8000",
    on_error: "block",
    timeout_ms: 2000,
  },
  mcp: {
    url: "https://mcp.example.com/mcp",
    auth_token_env: "MCP_TOKEN",
    allowed_tools: ["search"],
    allowed_origins: [],
    timeout_ms: 5000,
  },
  a2a: {
    url: "https://agent.example.com/rpc",
    card_url: "https://agent.example.com/card",
    auth_token_env: "A2A_TOKEN",
    timeout_ms: 5000,
  },
  cache: { ttl_ms: 60000, scope: "caller", max_entries: 1000 },
};

const CELLS: Record<string, string[]> = {
  models: ["openai-main", "gpt-4o-mini", "150 in / 600 out, micros per 1k", "pii", "short"],
  routing: ["weighted_round_robin", "a, b x3", "2", "30000 ms"],
  limits: ["60", "100000"],
  guardrails: ["block", "1", "0", "presidio"],
  plugins: ["llm_guard", "http://127.0.0.1:8000", "block", "2000 ms"],
  mcp: ["https://mcp.example.com/mcp", "MCP_TOKEN", "search", "—", "5000 ms"],
  a2a: [
    "https://agent.example.com/rpc",
    "https://agent.example.com/card",
    "A2A_TOKEN",
    "5000 ms",
  ],
  cache: ["1 min", "caller", "1000"],
};

const PAGES = Object.entries(KIND_PAGES);

describe("Resources", () => {
  it.each(PAGES)("lists the %s screen with its own columns", async (id, page) => {
    const spec = SPECS[id];
    gateway({ resources: { [page.kind]: [resource(page.kind, "demo", spec)] } });
    render(<Resources page={page} />);

    const table = await screen.findByRole("table");
    expect(screen.getByRole("heading", { level: 1, name: page.title })).toBeInTheDocument();
    expect(screen.getByText(page.description)).toBeInTheDocument();
    expect(
      within(table)
        .getAllByRole("columnheader")
        .map((header) => header.textContent),
    ).toEqual(["Name", ...page.columns.map((column) => column.header), "Actions"]);

    const cells = within(table)
      .getAllByRole("cell")
      .map((cell) => cell.textContent);
    expect(cells.slice(0, cells.length - 1)).toEqual(["demo", ...CELLS[id]]);
    expect(within(table).getByRole("button", { name: "Edit" })).toBeInTheDocument();
    expect(within(table).getByRole("button", { name: "Delete" })).toBeInTheDocument();
  });

  it.each(PAGES)("starts a new %s from that kind's template", async (_id, page) => {
    gateway();
    render(<Resources page={page} />);
    await screen.findByText("No " + page.title.toLowerCase() + " yet.");

    await userEvent.click(screen.getByRole("button", { name: "New " + page.singular }));

    expect(screen.getByRole("heading", { name: "New " + page.singular })).toBeInTheDocument();
    expect(screen.getByLabelText("Spec")).toHaveValue(JSON.stringify(page.template, null, 2));
    expect(screen.getByText(page.hint)).toBeInTheDocument();
    expect(screen.getByLabelText("Name")).not.toHaveAttribute("readonly");
  });

  it.each(PAGES)("creates, edits and deletes on the %s screen", async (id, page) => {
    const spec = SPECS[id];
    const state = gateway({ resources: { [page.kind]: [resource(page.kind, "demo", spec)] } });
    render(<Resources page={page} />);
    await screen.findByRole("table");

    await userEvent.click(screen.getByRole("button", { name: "New " + page.singular }));
    await userEvent.type(screen.getByLabelText("Name"), "fresh");
    await userEvent.click(screen.getByRole("button", { name: "Save " + page.singular }));

    await waitFor(() => expect(state.calls.some((call) => call.method === "POST")).toBe(true));
    const post = state.calls.find((call) => call.method === "POST");
    expect(post?.url).toBe("/admin/v1/resources/" + page.kind);
    expect(post?.body).toEqual({ name: "fresh", spec: page.template });
    expect(await screen.findByText("Created fresh.")).toBeInTheDocument();

    await userEvent.click(screen.getByRole("button", { name: "Edit" }));
    expect(screen.getByRole("heading", { name: "Edit demo" })).toBeInTheDocument();
    expect(screen.getByLabelText("Name")).toHaveAttribute("readonly");
    expect(screen.getByLabelText("Spec")).toHaveValue(JSON.stringify(spec, null, 2));
    await userEvent.click(screen.getByRole("button", { name: "Save " + page.singular }));

    await waitFor(() => expect(state.calls.some((call) => call.method === "PUT")).toBe(true));
    const put = state.calls.find((call) => call.method === "PUT");
    expect(put?.url).toBe("/admin/v1/resources/" + page.kind + "/demo");
    expect(put?.body).toEqual({ spec });
    expect(await screen.findByText("Saved demo.")).toBeInTheDocument();

    await userEvent.click(screen.getByRole("button", { name: "Delete" }));
    expect(state.calls.some((call) => call.method === "DELETE")).toBe(false);
    await userEvent.click(screen.getByRole("button", { name: "Confirm delete" }));

    await waitFor(() => expect(state.calls.some((call) => call.method === "DELETE")).toBe(true));
    const del = state.calls.find((call) => call.method === "DELETE");
    expect(del?.url).toBe("/admin/v1/resources/" + page.kind + "/demo");
    expect(await screen.findByText("Deleted demo.")).toBeInTheDocument();
  });

  it("refuses a nameless or malformed spec before calling the gateway", async () => {
    const state = gateway();
    const page = KIND_PAGES.models;
    render(<Resources page={page} />);
    await screen.findByText("No models yet.");

    await userEvent.click(screen.getByRole("button", { name: "New model" }));
    await userEvent.click(screen.getByRole("button", { name: "Save model" }));
    expect(await screen.findByRole("alert")).toHaveTextContent("The name is required.");

    await userEvent.type(screen.getByLabelText("Name"), "demo");
    await userEvent.clear(screen.getByLabelText("Spec"));
    await userEvent.type(screen.getByLabelText("Spec"), "not json");
    await userEvent.click(screen.getByRole("button", { name: "Save model" }));
    expect(await screen.findByRole("alert")).toHaveTextContent("The spec is not valid JSON.");

    await userEvent.clear(screen.getByLabelText("Spec"));
    fireEvent.change(screen.getByLabelText("Spec"), { target: { value: "[1, 2]" } });
    await userEvent.click(screen.getByRole("button", { name: "Save model" }));
    expect(await screen.findByRole("alert")).toHaveTextContent("The spec must be a JSON object.");

    expect(state.calls.filter((call) => call.method !== "GET")).toHaveLength(0);
  });

  it("shows Loading while the list is in flight", async () => {
    vi.stubGlobal("fetch", vi.fn(() => new Promise(() => {})));
    render(<Resources page={KIND_PAGES.cache} />);

    expect(await screen.findByText("Loading…")).toBeInTheDocument();
  });

  it("shows the gateway's complaint when the list cannot be read", async () => {
    gateway({}, (call) =>
      call.method === "GET"
        ? json({ error: { code: "unavailable", message: "the store is unreachable" } }, 503)
        : null,
    );
    render(<Resources page={KIND_PAGES.mcp} />);

    expect(await screen.findByRole("alert")).toHaveTextContent("the store is unreachable");
  });
});
