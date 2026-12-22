import { render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { expect, it } from "vitest";

import { App } from "../App";
import { setToken } from "../api";
import { gateway, json, resource, status, usageEvent } from "../test/server";
import { Playground } from "./Playground";
import { readChat } from "./chat";

const resources = { model: [resource("model", "local")] };
const content = 'data: {"choices":[{"delta":{"content":"hello"}}]}\r\n\r\n';
const save = async () => userEvent.click(await screen.findByText("Save and open playground"));

it("creates scoped access without sending inference or including secrets in examples", async () => {
  const state = gateway();
  render(<Playground />);
  await save();
  expect(await screen.findByLabelText("Caller key")).toHaveValue(state.createdKey);
  expect(state.calls.filter((c) => c.method === "POST").map((c) => c.url)).toEqual([
    "/admin/v1/provider-keys",
    "/admin/v1/resources/model",
    "/admin/v1/resources/limit_policy",
    "/admin/v1/api-keys",
  ]);
  expect(state.calls.at(-1)?.body).toMatchObject({
    allowed_models: ["my-model"],
    allowed_mcp_servers: [],
    allowed_a2a_agents: [],
    limit_policy: "my-model-limit",
  });
  expect(screen.getByText(/curl http/)).toHaveTextContent("$KALGATEWAY_KEY");
  expect(document.body.textContent).not.toContain(state.createdKey);
  expect(JSON.stringify([sessionStorage, localStorage])).not.toContain(state.createdKey);
});

it("resumes after provider creation and skips a saved limit", async () => {
  const state = gateway({
    resources: {
      provider_key: [
        resource("provider_key", "my-model-provider", {
          provider: "openai_compatible",
          base_url: "http://host.docker.internal:11434/v1",
        }),
      ],
      limit_policy: [resource("limit_policy", "my-model-limit", { requests_per_minute: 60 })],
    },
  });
  render(<Playground />);
  await save();
  await screen.findByLabelText("Caller key");
  expect(state.calls.filter((c) => c.method === "POST").map((c) => c.url)).toEqual([
    "/admin/v1/resources/model",
    "/admin/v1/api-keys",
  ]);
});

it("keeps the wizard off the viewer screen", async () => {
  setToken("control");
  window.location.hash = "#/playground";
  gateway({ status: { ...status, identity: { name: "guest", role: "viewer" } } });
  render(<App />);
  await screen.findByText("guest");
  expect(screen.queryByText("Connect model")).toBeNull();
  expect(screen.queryByText("Save and open playground")).toBeNull();
});

it("streams fragmented content with caller auth and finds usage by request id", async () => {
  setToken("control");
  const state = gateway({ resources, usage: [usageEvent] }, (c) =>
    c.url.startsWith("/console-api")
      ? new Response(
          new ReadableStream({
            start(controller) {
              for (const part of [
                ': hi\n\ndata: {"choices":[{"delta":{"role":"assistant"}}]}\n\n',
                content.slice(0, 7),
                content.slice(7),
                "data: [DONE]\n\n",
              ])
                controller.enqueue(new TextEncoder().encode(part));
              controller.close();
            },
          }),
          { headers: { "x-kalgateway-request-id": "r1" } },
        )
      : null,
  );
  render(<Playground />);
  await userEvent.type(await screen.findByLabelText("Caller key"), "caller");
  await userEvent.click(screen.getByText("Send"));
  expect(await screen.findByText("hello")).toBeInTheDocument();
  await screen.findByText("$0.001234");
  expect(state.calls.find((c) => c.url.startsWith("/console-api"))?.auth).toBe("Bearer caller");
  expect(state.calls.at(-1)?.url).toContain("request_id=r1");
  expect(screen.getByText("10 / 5")).toBeInTheDocument();
});

it("aborts an in-flight request", async () => {
  let signal: AbortSignal | null | undefined;
  gateway({ resources }, (c) => {
    if (!c.url.startsWith("/console-api")) return null;
    return new Response(
      new ReadableStream({
        start(ctrl) {
          signal?.addEventListener("abort", () =>
            ctrl.error(new DOMException("Aborted", "AbortError")),
          );
        },
      }),
    );
  });
  const stub = globalThis.fetch;
  globalThis.fetch = (url, options) => {
    signal = options?.signal;
    return stub(url, options);
  };
  render(<Playground />);
  await userEvent.type(await screen.findByLabelText("Caller key"), "caller");
  await userEvent.click(screen.getByText("Send"));
  await userEvent.click(await screen.findByText("Stop"));
  await waitFor(() => expect(screen.getByRole("status")).toHaveTextContent("Stopped"));
});

it.each([
  [403, "model_not_allowed", "policy"],
  [429, "budget_exceeded", "Spending"],
  [502, "upstream_error", "provider address"],
  [504, "timeout", "timed out"],
  [401, "invalid", "credentials"],
] as const)("explains HTTP %s", async (http, code, message) => {
  await expect(readChat(json({ error: { code } }, http), true, () => {})).rejects.toThrow(message);
});

it("detects an early disconnect", async () => {
  await expect(readChat(new Response(content), true, () => {})).rejects.toThrow(
    "before completion",
  );
});
