import { render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { describe, expect, it } from "vitest";

import { gateway, json, resource, stubFetch } from "../test/server";
import { ProviderKeys } from "./ProviderKeys";

const stored = resource("provider_key", "openai-main", {
  provider: "openai",
  base_url: "https://api.openai.com/v1",
  headers: { "x-a": "1", "x-b": "2" },
});

describe("ProviderKeys", () => {
  it("lists the keys without ever showing a secret", async () => {
    gateway({ resources: { provider_key: [stored] } });
    render(<ProviderKeys />);

    const row = await screen.findByRole("row", { name: /openai-main/ });
    const cells = within(row)
      .getAllByRole("cell")
      .map((cell) => cell.textContent);
    expect(cells.slice(0, 4)).toEqual([
      "openai-main",
      "openai",
      "https://api.openai.com/v1",
      "2",
    ]);
    expect(screen.getByRole("heading", { level: 1, name: "Provider keys" })).toBeInTheDocument();
    expect(document.body.textContent).not.toContain("sk-");
  });

  it("says when there are none", async () => {
    gateway();
    render(<ProviderKeys />);

    expect(await screen.findByText("No provider keys yet.")).toBeInTheDocument();
  });

  it("refuses an incomplete form before calling the gateway", async () => {
    const state = gateway();
    render(<ProviderKeys />);
    await screen.findByText("No provider keys yet.");

    await userEvent.click(screen.getByRole("button", { name: "New provider key" }));
    expect(screen.getByRole("heading", { name: "New provider key" })).toBeInTheDocument();
    expect(screen.getByLabelText("API key")).toHaveAttribute("type", "password");

    await userEvent.click(screen.getByRole("button", { name: "Save provider key" }));
    expect(await screen.findByRole("alert")).toHaveTextContent("The name is required.");

    await userEvent.type(screen.getByLabelText("Name"), "openai-main");
    await userEvent.click(screen.getByRole("button", { name: "Save provider key" }));
    expect(await screen.findByRole("alert")).toHaveTextContent(
      "The upstream API key is required.",
    );

    await userEvent.type(screen.getByLabelText("API key"), "sk-test");
    await userEvent.selectOptions(screen.getByLabelText("Provider"), "openai_compatible");
    await userEvent.click(screen.getByRole("button", { name: "Save provider key" }));
    expect(await screen.findByRole("alert")).toHaveTextContent(
      "An OpenAI-compatible key needs a base URL.",
    );

    expect(state.calls.filter((call) => call.method === "POST")).toHaveLength(0);
  });

  it("stores a key and says the secret is sealed", async () => {
    const state = gateway();
    render(<ProviderKeys />);
    await screen.findByText("No provider keys yet.");

    await userEvent.click(screen.getByRole("button", { name: "New provider key" }));
    await userEvent.type(screen.getByLabelText("Name"), "  openai-main  ");
    await userEvent.type(screen.getByLabelText("API key"), " sk-test ");
    await userEvent.click(screen.getByRole("button", { name: "Save provider key" }));

    expect(
      await screen.findByText("Stored openai-main. The secret is sealed and never shown again."),
    ).toBeInTheDocument();

    const post = state.calls.find((call) => call.method === "POST");
    expect(post?.url).toBe("/admin/v1/provider-keys");
    expect(post?.body).toEqual({ name: "openai-main", provider: "openai", api_key: "sk-test" });
    expect(screen.queryByRole("heading", { name: "New provider key" })).not.toBeInTheDocument();
  });

  it("sends the base URL when one is given", async () => {
    const state = gateway();
    render(<ProviderKeys />);
    await screen.findByText("No provider keys yet.");

    await userEvent.click(screen.getByRole("button", { name: "New provider key" }));
    await userEvent.type(screen.getByLabelText("Name"), "local");
    await userEvent.selectOptions(screen.getByLabelText("Provider"), "openai_compatible");
    await userEvent.type(screen.getByLabelText("Base URL"), "http://127.0.0.1:11434/v1");
    await userEvent.type(screen.getByLabelText("API key"), "sk-test");
    await userEvent.click(screen.getByRole("button", { name: "Save provider key" }));

    await screen.findByText(/Stored local/);
    const post = state.calls.find((call) => call.method === "POST");
    expect(post?.body).toEqual({
      name: "local",
      provider: "openai_compatible",
      api_key: "sk-test",
      base_url: "http://127.0.0.1:11434/v1",
    });
  });

  it("shows the gateway's complaint when a key cannot be stored", async () => {
    gateway({}, (call) =>
      call.method === "POST"
        ? json({ error: { code: "invalid", message: "the provider is unknown" } }, 400)
        : null,
    );
    render(<ProviderKeys />);
    await screen.findByText("No provider keys yet.");

    await userEvent.click(screen.getByRole("button", { name: "New provider key" }));
    await userEvent.type(screen.getByLabelText("Name"), "local");
    await userEvent.type(screen.getByLabelText("API key"), "sk-test");
    await userEvent.click(screen.getByRole("button", { name: "Save provider key" }));

    expect(await screen.findByRole("alert")).toHaveTextContent("the provider is unknown");
  });

  it("deletes only after a confirmation", async () => {
    const state = gateway({ resources: { provider_key: [stored] } });
    render(<ProviderKeys />);
    await screen.findByRole("row", { name: /openai-main/ });

    await userEvent.click(screen.getByRole("button", { name: "Delete" }));
    expect(state.calls.filter((call) => call.method === "DELETE")).toHaveLength(0);

    await userEvent.click(screen.getByRole("button", { name: "Cancel" }));
    expect(screen.getByRole("button", { name: "Delete" })).toBeInTheDocument();

    await userEvent.click(screen.getByRole("button", { name: "Delete" }));
    await userEvent.click(screen.getByRole("button", { name: "Confirm delete" }));

    await waitFor(() =>
      expect(state.calls.some((call) => call.method === "DELETE")).toBe(true),
    );
    const del = state.calls.find((call) => call.method === "DELETE");
    expect(del?.url).toBe("/admin/v1/provider-keys/openai-main");
    expect(await screen.findByText("Deleted openai-main.")).toBeInTheDocument();
  });

  it("shows the error when the list cannot be read", async () => {
    stubFetch(() => json({ error: { code: "unavailable", message: "the store is unreachable" } }, 503));
    render(<ProviderKeys />);

    expect(await screen.findByRole("alert")).toHaveTextContent("the store is unreachable");
  });
});
