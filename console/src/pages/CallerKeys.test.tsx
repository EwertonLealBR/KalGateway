import { render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { describe, expect, it, vi } from "vitest";

import { apiKey, gateway, json, resource } from "../test/server";
import { CallerKeys } from "./CallerKeys";

const active = apiKey;
const revoked = { ...apiKey, id: "k2", name: "old", revoked_at: "2026-01-01T00:00:00Z" };
const expired = { ...apiKey, id: "k3", name: "stale", expires_at: "2020-01-01T00:00:00Z" };

const choices = {
  model: [resource("model", "zeta"), resource("model", "alpha")],
  routing_model: [resource("routing_model", "mid")],
  mcp_server: [resource("mcp_server", "docs")],
  a2a_agent: [resource("a2a_agent", "planner")],
  limit_policy: [resource("limit_policy", "burst")],
};

describe("CallerKeys", () => {
  it("lists keys with their state and only offers to revoke live ones", async () => {
    gateway({ apiKeys: [active, revoked, expired] });
    render(<CallerKeys />);

    const live = await screen.findByRole("row", { name: /app/ });
    const cells = within(live)
      .getAllByRole("cell")
      .map((cell) => cell.textContent);
    expect(cells.slice(0, 8)).toEqual([
      "app",
      "ki_abcdef",
      "my-model",
      "none",
      "none",
      "—",
      "—",
      "Active",
    ]);

    const revokedRow = screen.getByRole("row", { name: /old/ });
    const expiredRow = screen.getByRole("row", { name: /stale/ });
    expect(revokedRow).toHaveTextContent("Revoked");
    expect(expiredRow).toHaveTextContent("Expired");
    // A revoked key is final, so it offers nothing; an expired one may still be revoked.
    expect(within(revokedRow).queryByRole("button", { name: "Revoke" })).toBeNull();
    expect(within(expiredRow).getByRole("button", { name: "Revoke" })).toBeInTheDocument();
    expect(screen.getAllByRole("button", { name: "Revoke" })).toHaveLength(2);
  });

  it("offers every model, server, agent and policy in the form", async () => {
    gateway({ apiKeys: [], resources: choices });
    render(<CallerKeys />);
    await screen.findByText("No caller keys yet.");

    await userEvent.click(screen.getByRole("button", { name: "New caller key" }));

    for (const name of ["alpha", "mid", "zeta"]) {
      expect(screen.getByRole("checkbox", { name })).toBeInTheDocument();
    }
    expect(screen.getByRole("checkbox", { name: "docs" })).toBeInTheDocument();
    expect(screen.getByRole("checkbox", { name: "planner" })).toBeInTheDocument();
    expect(within(screen.getByLabelText("Limit policy")).getAllByRole("option")).toHaveLength(2);
    expect(screen.getAllByText("No selection denies access.")).toHaveLength(3);
  });

  it("keeps wildcard grants exclusive and category-specific", async () => {
    const state = gateway({ resources: choices });
    render(<CallerKeys />);
    await screen.findByText("No caller keys yet.");
    await userEvent.click(screen.getByRole("button", { name: "New caller key" }));
    const all = screen.getByRole("checkbox", { name: "Allow all current and future models" });
    const alpha = screen.getByRole("checkbox", { name: "alpha" });
    await userEvent.click(all);
    await userEvent.click(alpha);
    expect(all).not.toBeChecked();
    await userEvent.click(all);
    expect(alpha).not.toBeChecked();
    await userEvent.type(screen.getByLabelText("Name"), "wild");
    await userEvent.click(screen.getByRole("button", { name: "Create caller key" }));
    await waitFor(() =>
      expect(state.calls.find((call) => call.method === "POST")?.body).toMatchObject({
        allowed_models: ["*"],
        allowed_mcp_servers: [],
        allowed_a2a_agents: [],
      })
    );
  });

  it("says what an empty choice list means", async () => {
    gateway({ apiKeys: [] });
    render(<CallerKeys />);
    await screen.findByText("No caller keys yet.");

    await userEvent.click(screen.getByRole("button", { name: "New caller key" }));

    expect(screen.getByText("No models exist yet.")).toBeInTheDocument();
    expect(screen.getByText("No MCP servers exist yet.")).toBeInTheDocument();
    expect(screen.getByText("No A2A agents exist yet.")).toBeInTheDocument();
  });

  it("requires a name", async () => {
    const state = gateway({ apiKeys: [], resources: choices });
    render(<CallerKeys />);
    await screen.findByText("No caller keys yet.");

    await userEvent.click(screen.getByRole("button", { name: "New caller key" }));
    await userEvent.click(screen.getByRole("button", { name: "Create caller key" }));

    expect(await screen.findByRole("alert")).toHaveTextContent("The name is required.");
    expect(state.calls.filter((call) => call.method === "POST")).toHaveLength(0);
  });

  it("creates a key, shows the plaintext once, and copies it", async () => {
    const writeText = vi.fn(async () => undefined);
    Object.defineProperty(navigator, "clipboard", { value: { writeText }, configurable: true });

    const state = gateway({ apiKeys: [], resources: choices });
    render(<CallerKeys />);
    await screen.findByText("No caller keys yet.");

    await userEvent.click(screen.getByRole("button", { name: "New caller key" }));
    await userEvent.type(screen.getByLabelText("Name"), "app2");
    await userEvent.click(screen.getByRole("checkbox", { name: "alpha" }));
    await userEvent.click(screen.getByRole("checkbox", { name: "docs" }));
    await userEvent.selectOptions(screen.getByLabelText("Limit policy"), "burst");
    await userEvent.type(screen.getByLabelText("Expires at"), "2027-01-01T00:00:00Z");
    await userEvent.click(screen.getByRole("button", { name: "Create caller key" }));

    expect(await screen.findByText("Created app2.")).toBeInTheDocument();
    expect(screen.getByRole("heading", { name: "Copy the key for app2" })).toBeInTheDocument();
    expect(screen.getByText("ki_live_plaintext")).toBeInTheDocument();
    expect(screen.getByText("Not copied yet.")).toBeInTheDocument();

    const post = state.calls.find((call) => call.method === "POST");
    expect(post?.url).toBe("/admin/v1/api-keys");
    expect(post?.body).toEqual({
      name: "app2",
      allowed_models: ["alpha"],
      allowed_mcp_servers: ["docs"],
      allowed_a2a_agents: [],
      limit_policy: "burst",
      expires_at: "2027-01-01T00:00:00Z",
    });

    await userEvent.click(screen.getByRole("button", { name: "Copy key" }));
    await waitFor(() => expect(writeText).toHaveBeenCalledWith("ki_live_plaintext"));
    expect(await screen.findByText("Copied.")).toBeInTheDocument();

    await userEvent.click(screen.getByRole("button", { name: "Hide" }));
    expect(screen.queryByText("ki_live_plaintext")).not.toBeInTheDocument();
  });

  it("revokes only after a confirmation", async () => {
    const state = gateway({ apiKeys: [active] });
    render(<CallerKeys />);
    await screen.findByRole("row", { name: /app/ });

    await userEvent.click(screen.getByRole("button", { name: "Revoke" }));
    expect(state.calls.filter((call) => call.method === "DELETE")).toHaveLength(0);

    await userEvent.click(screen.getByRole("button", { name: "Confirm revoke" }));

    await waitFor(() => expect(state.calls.some((call) => call.method === "DELETE")).toBe(true));
    const del = state.calls.find((call) => call.method === "DELETE");
    expect(del?.url).toBe("/admin/v1/api-keys/k1");
    expect(await screen.findByText("Revoked the key.")).toBeInTheDocument();
  });

  it("shows the gateway's complaint when a key cannot be created", async () => {
    gateway({ apiKeys: [], resources: choices }, (call) =>
      call.method === "POST"
        ? json({ error: { code: "invalid", message: "the limit policy is unknown" } }, 400)
        : null
    );
    render(<CallerKeys />);
    await screen.findByText("No caller keys yet.");

    await userEvent.click(screen.getByRole("button", { name: "New caller key" }));
    await userEvent.type(screen.getByLabelText("Name"), "app2");
    await userEvent.click(screen.getByRole("button", { name: "Create caller key" }));

    expect(await screen.findByRole("alert")).toHaveTextContent("the limit policy is unknown");
    expect(screen.queryByText("ki_live_plaintext")).not.toBeInTheDocument();
  });
});
