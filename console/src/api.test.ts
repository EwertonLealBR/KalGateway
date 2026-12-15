import { describe, expect, it, vi } from "vitest";

import {
  ApiError,
  UNAUTHORIZED_EVENT,
  createApiKey,
  getMetricsText,
  getToken,
  listResources,
  revokeApiKey,
  setToken,
} from "./api";
import { json, noContent, stubFetch, text } from "./test/server";

describe("the admin token", () => {
  it("is kept for the tab and can be cleared", () => {
    expect(getToken()).toBeNull();
    setToken("secret");
    expect(getToken()).toBe("secret");
    setToken(null);
    expect(getToken()).toBeNull();
  });
});

describe("requests", () => {
  it("carry the token as a bearer header", async () => {
    setToken("secret");
    const spy = stubFetch(() => json({ data: [] }));
    await listResources("model");
    const init = spy.mock.calls[0][1] as RequestInit;
    expect((init.headers as Headers).get("Authorization")).toBe("Bearer secret");
  });

  it("ask for the kind they list", async () => {
    const spy = stubFetch(() => json({ data: [] }));
    await listResources("provider_key");
    expect(String(spy.mock.calls[0][0])).toBe("/admin/v1/resources?kind=provider_key");
  });

  it("raise the unauthorized event on 401", async () => {
    const seen = vi.fn();
    window.addEventListener(UNAUTHORIZED_EVENT, seen);
    stubFetch(() => json({ error: { code: "unauthorized", message: "no" } }, 401));
    await expect(listResources()).rejects.toBeInstanceOf(ApiError);
    expect(seen).toHaveBeenCalled();
    window.removeEventListener(UNAUTHORIZED_EVENT, seen);
  });

  it("turn an error body into an ApiError carrying the server's message", async () => {
    stubFetch(() => json({ error: { code: "invalid_request", message: "name is required" } }, 400));
    await expect(
      createApiKey({
        name: "",
        allowed_models: [],
        allowed_mcp_servers: [],
        allowed_a2a_agents: [],
      }),
    ).rejects.toMatchObject({
      status: 400,
      code: "invalid_request",
      message: "name is required",
    });
  });

  it("treat 204 as no content", async () => {
    stubFetch(() => noContent());
    await expect(revokeApiKey("k1")).resolves.toBeUndefined();
  });

  it("read metrics as text", async () => {
    stubFetch(() => text("kalgateway_requests_total 3\n"));
    await expect(getMetricsText()).resolves.toContain("kalgateway_requests_total");
  });

  it("refuse metrics that cannot be read", async () => {
    stubFetch(() => json({}, 500));
    await expect(getMetricsText()).rejects.toBeInstanceOf(ApiError);
  });
});
