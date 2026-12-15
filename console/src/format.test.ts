import { describe, expect, it } from "vitest";

import { ApiError } from "./api";
import {
  errorMessage,
  formatCost,
  formatList,
  formatNumber,
  formatText,
  formatTime,
  specText,
} from "./format";

describe("format", () => {
  it("shows a cost in dollars, and a fraction of a cent in full", () => {
    expect(formatCost(null)).toBe("—");
    expect(formatCost(0)).toBe("$0.00");
    expect(formatCost(1_500_000)).toBe("$1.50");
    expect(formatCost(1)).toBe("$0.000001");
  });

  it("shows a time, and gives back what it cannot read", () => {
    expect(formatTime(null)).toBe("—");
    expect(formatTime("not a date")).toBe("not a date");
    expect(formatTime("2026-01-02T03:04:05Z")).toContain("2026");
  });

  it("shows an empty list as every one", () => {
    expect(formatList([])).toBe("all");
    expect(formatList(null)).toBe("all");
    expect(formatList(["a", "b"])).toBe("a, b");
  });

  it("shows an empty string as a dash", () => {
    expect(formatText("")).toBe("—");
    expect(formatText(null)).toBe("—");
    expect(formatText("x")).toBe("x");
  });

  it("reads a spec field without trusting its shape", () => {
    expect(specText({}, "a")).toBe("—");
    expect(specText({ a: null }, "a")).toBe("—");
    expect(specText({ a: "x" }, "a")).toBe("x");
    expect(specText({ a: 3 }, "a")).toBe("3");
    expect(specText({ a: false }, "a")).toBe("false");
    expect(specText({ a: { b: 1 } }, "a")).toBe('{"b":1}');
  });

  it("groups thousands", () => {
    expect(formatNumber(1234567)).toBe("1,234,567");
  });

  it("reports the message of whatever went wrong", () => {
    expect(errorMessage(new ApiError(400, "code", "message"))).toBe("message");
    expect(errorMessage(new Error("boom"))).toBe("boom");
    expect(errorMessage("plain")).toBe("plain");
  });
});
