import { render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { describe, expect, it, vi } from "vitest";

import { getToken } from "../api";
import { gateway, json, stubFetch } from "../test/server";
import { SignIn } from "./SignIn";

describe("SignIn", () => {
  it("asks for your control token and refuses an empty one", async () => {
    const spy = stubFetch(() => json({}, 500));
    const onSignedIn = vi.fn();
    render(<SignIn onSignedIn={onSignedIn} />);

    const field = screen.getByLabelText("Control token");
    expect(field).toHaveAttribute("type", "password");
    expect(screen.getByText("KalGateway")).toBeInTheDocument();
    expect(screen.getByText(/personal control token/)).toBeInTheDocument();

    await userEvent.click(screen.getByRole("button", { name: "Sign in" }));

    expect(await screen.findByRole("alert")).toHaveTextContent("Enter your control token.");
    expect(onSignedIn).not.toHaveBeenCalled();
    expect(spy).not.toHaveBeenCalled();
    expect(getToken()).toBeNull();
  });

  it("signs in with a token the gateway accepts, trimmed", async () => {
    const state = gateway();
    const onSignedIn = vi.fn();
    render(<SignIn onSignedIn={onSignedIn} />);

    await userEvent.type(screen.getByLabelText("Control token"), "  secret  ");
    await userEvent.click(screen.getByRole("button", { name: "Sign in" }));

    await waitFor(() => expect(onSignedIn).toHaveBeenCalledWith("secret"));
    expect(getToken()).toBe("secret");
    expect(state.calls).toHaveLength(1);
    expect(state.calls[0].method).toBe("GET");
    expect(state.calls[0].url).toBe("/admin/v1/status");
    expect(state.calls[0].auth).toBe("Bearer secret");
  });

  it("says so when the gateway refuses the token, and keeps nothing", async () => {
    stubFetch(() => json({ error: { code: "unauthorized", message: "no" } }, 401));
    const onSignedIn = vi.fn();
    render(<SignIn onSignedIn={onSignedIn} />);

    await userEvent.type(screen.getByLabelText("Control token"), "wrong");
    await userEvent.click(screen.getByRole("button", { name: "Sign in" }));

    expect(await screen.findByRole("alert")).toHaveTextContent("The gateway refused that token.");
    expect(onSignedIn).not.toHaveBeenCalled();
    expect(getToken()).toBeNull();
  });

  it("says so when the gateway cannot be reached", async () => {
    stubFetch(() => {
      throw new TypeError("failed to fetch");
    });
    const onSignedIn = vi.fn();
    render(<SignIn onSignedIn={onSignedIn} />);

    await userEvent.type(screen.getByLabelText("Control token"), "secret");
    await userEvent.click(screen.getByRole("button", { name: "Sign in" }));

    expect(await screen.findByRole("alert")).toHaveTextContent("The gateway could not be reached.");
    expect(getToken()).toBeNull();
  });

  it("shows the button as busy while the gateway answers", async () => {
    vi.stubGlobal("fetch", vi.fn(() => new Promise(() => {})));
    render(<SignIn onSignedIn={vi.fn()} />);

    await userEvent.type(screen.getByLabelText("Control token"), "secret");
    await userEvent.click(screen.getByRole("button", { name: "Sign in" }));

    await waitFor(() =>
      expect(screen.getByRole("button", { name: "Signing in…" })).toBeDisabled(),
    );
  });
});
