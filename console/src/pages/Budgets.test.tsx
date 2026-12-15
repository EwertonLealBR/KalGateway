import { render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { expect, it } from "vitest";
import { Budgets } from "./Budgets";
import { apiKey, gateway, json } from "../test/server";

it("assigns a team by caller IDs and preserves exact micro amounts and zero limits", async () => {
  const state = gateway({ apiKeys: [apiKey, { ...apiKey, id: "k2", name: "runner" }] });
  render(<Budgets />);
  await userEvent.click(screen.getByText("New budget"));
  await userEvent.type(screen.getByLabelText("Name"), "lab");
  await userEvent.selectOptions(screen.getByLabelText("Scope"), "team");
  await userEvent.click(await screen.findByRole("checkbox", { name: /app/ }));
  await userEvent.click(screen.getByRole("checkbox", { name: /runner/ }));
  await userEvent.type(screen.getByLabelText("Daily (USD)"), "0.000001");
  await userEvent.type(screen.getByLabelText("Monthly (USD)"), "0");
  await userEvent.click(screen.getByText("Save budget"));
  await waitFor(() =>
    expect(state.calls.find((c) => c.method === "POST")?.body).toEqual({
      name: "lab",
      spec: { scope: "team", caller_key_ids: ["k1", "k2"], daily_micros: 1, monthly_micros: 0 },
    })
  );
});

it("shows exhausted budgets and keeps the exact cap when editing", async () => {
  gateway({ apiKeys: [apiKey] }, (c) =>
    c.url === "/admin/v1/budgets"
      ? json({
          data: [
            {
              name: "plant",
              spec: { scope: "device", caller_key_ids: ["k1"], weekly_micros: 10000000 },
              spent_nanos: { daily: 0, weekly: 10000000000, monthly: 10000000000 },
            },
          ],
        })
      : null
  );
  render(<Budgets />);
  expect(await screen.findByText("Limit reached")).toBeInTheDocument();
  await userEvent.click(screen.getByText("Edit"));
  expect(screen.getByLabelText("Weekly (USD)")).toHaveValue("10");
  expect(screen.getByRole("checkbox")).toBeChecked();
});
