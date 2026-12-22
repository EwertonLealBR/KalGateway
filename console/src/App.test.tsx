import { render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { describe, expect, it, vi } from "vitest";

import { App } from "./App";
import { getToken, setToken, UNAUTHORIZED_EVENT } from "./api";
import { KIND_PAGES } from "./kinds";
import { gateway, status } from "./test/server";

const SCREENS: [string, string][] = [
  ["overview", "Overview"],
  ["playground", "Playground"],
  ["models", KIND_PAGES.models.title],
  ["provider-keys", "Provider keys"],
  ["caller-keys", "Caller keys"],
  ["routing", KIND_PAGES.routing.title],
  ["limits", KIND_PAGES.limits.title],
  ["budgets", "Budgets"],
  ["guardrails", KIND_PAGES.guardrails.title],
  ["plugins", KIND_PAGES.plugins.title],
  ["cache", KIND_PAGES.cache.title],
  ["mcp", KIND_PAGES.mcp.title],
  ["a2a", KIND_PAGES.a2a.title],
];

describe("App", () => {
  it("shows the signed-in identity and disables changes for viewers", async () => {
    gateway({ status: { ...status, identity: { name: "sam", role: "viewer" } } });
    setToken("secret");
    window.location.hash = "#/caller-keys";
    render(<App />);
    expect(await screen.findByText("sam")).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "New caller key" })).toBeDisabled();
  });

  it("shows the sign-in screen when no token is held", () => {
    gateway();
    render(<App />);

    expect(screen.getByLabelText("Control token")).toBeInTheDocument();
    expect(screen.queryByRole("navigation", { name: "Sections" })).not.toBeInTheDocument();
  });

  it("signs in and lands on the overview", async () => {
    gateway();
    render(<App />);

    await userEvent.type(screen.getByLabelText("Control token"), "secret");
    await userEvent.click(screen.getByRole("button", { name: "Sign in" }));

    expect(await screen.findByRole("heading", { level: 1, name: "Overview" })).toBeInTheDocument();
    expect(getToken()).toBe("secret");
  });

  it("offers every section, marks the current one and shows the logo", async () => {
    gateway();
    setToken("secret");
    const { container } = render(<App />);

    const nav = await screen.findByRole("navigation", { name: "Sections" });
    const links = within(nav).getAllByRole("link");
    expect(links.map((link) => link.textContent)).toEqual(SCREENS.map(([, label]) => label));
    expect(links[0]).toHaveAttribute("aria-current", "page");
    expect(links[0]).toHaveAttribute("href", "#/overview");
    expect(container.querySelectorAll('img[src="/console/mark.svg"]')).toHaveLength(1);
    expect(screen.getByText("KalGateway")).toBeInTheDocument();
  });

  it.each(SCREENS)("opens the %s screen from the address bar", async (id, label) => {
    gateway({ status: { ...status, identity: { name: "sam", role: "admin" } } });
    setToken("secret");
    window.location.hash = "#/" + id;
    render(<App />);

    expect(await screen.findByRole("heading", { level: 1, name: label })).toBeInTheDocument();
  });

  it("follows a link to another section", async () => {
    gateway();
    setToken("secret");
    render(<App />);

    const nav = await screen.findByRole("navigation", { name: "Sections" });
    await userEvent.click(within(nav).getByRole("link", { name: "Cache" }));
    window.dispatchEvent(new HashChangeEvent("hashchange"));

    expect(await screen.findByRole("heading", { level: 1, name: "Cache" })).toBeInTheDocument();
    expect(within(nav).getByRole("link", { name: "Cache" })).toHaveAttribute(
      "aria-current",
      "page"
    );
  });

  it("falls back to the overview for an unknown section", async () => {
    gateway();
    setToken("secret");
    window.location.hash = "#/nowhere";
    render(<App />);

    expect(await screen.findByRole("heading", { level: 1, name: "Overview" })).toBeInTheDocument();
  });

  it("scrolls the current section into view when the sections scroll", async () => {
    gateway();
    setToken("secret");
    const scrollIntoView = vi.spyOn(Element.prototype, "scrollIntoView");
    render(<App />);

    const nav = await screen.findByRole("navigation", { name: "Sections" });
    // jsdom measures nothing, so say that the row of sections overflows.
    Object.defineProperty(nav, "scrollWidth", { value: 1117, configurable: true });
    Object.defineProperty(nav, "clientWidth", { value: 358, configurable: true });

    await userEvent.click(within(nav).getByRole("link", { name: "A2A agents" }));
    window.dispatchEvent(new HashChangeEvent("hashchange"));

    expect(
      await screen.findByRole("heading", { level: 1, name: "A2A agents" })
    ).toBeInTheDocument();
    expect(scrollIntoView).toHaveBeenCalledWith({ block: "nearest", inline: "center" });
    expect(scrollIntoView.mock.instances[0]).toBe(
      within(nav).getByRole("link", { name: "A2A agents" })
    );
  });

  it("leaves the page alone when the sections fit", async () => {
    gateway();
    setToken("secret");
    const scrollIntoView = vi.spyOn(Element.prototype, "scrollIntoView");
    render(<App />);

    const nav = await screen.findByRole("navigation", { name: "Sections" });
    Object.defineProperty(nav, "scrollWidth", { value: 358, configurable: true });
    Object.defineProperty(nav, "clientWidth", { value: 358, configurable: true });

    await userEvent.click(within(nav).getByRole("link", { name: "Cache" }));
    window.dispatchEvent(new HashChangeEvent("hashchange"));

    await screen.findByRole("heading", { level: 1, name: "Cache" });
    expect(scrollIntoView).not.toHaveBeenCalled();
  });

  it("remembers the theme", async () => {
    gateway();
    setToken("secret");
    render(<App />);

    await userEvent.click(await screen.findByRole("button", { name: "Use dark theme" }));

    await waitFor(() => expect(document.documentElement.dataset.theme).toBe("dark"));
    expect(localStorage.getItem("kalgateway.theme")).toBe("dark");
    expect(screen.getByRole("button", { name: "Use light theme" })).toBeInTheDocument();
  });

  it("starts in the stored theme", async () => {
    gateway();
    setToken("secret");
    localStorage.setItem("kalgateway.theme", "dark");
    render(<App />);

    await waitFor(() => expect(document.documentElement.dataset.theme).toBe("dark"));
    expect(await screen.findByRole("button", { name: "Use light theme" })).toBeInTheDocument();
  });

  it("signs out and forgets the token", async () => {
    gateway();
    setToken("secret");
    render(<App />);

    await userEvent.click(await screen.findByRole("button", { name: "Sign out" }));

    expect(await screen.findByLabelText("Control token")).toBeInTheDocument();
    expect(getToken()).toBeNull();
  });

  it("signs out when the gateway answers 401", async () => {
    gateway();
    setToken("secret");
    render(<App />);
    await screen.findByRole("navigation", { name: "Sections" });

    window.dispatchEvent(new Event(UNAUTHORIZED_EVENT));

    expect(await screen.findByLabelText("Control token")).toBeInTheDocument();
    expect(getToken()).toBeNull();
  });
});
