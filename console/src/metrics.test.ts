import { describe, expect, it } from "vitest";

import { parseMetrics, total, totalWhere } from "./metrics";
import { metricsText } from "./test/server";

describe("metrics", () => {
  it("reads names, labels and values", () => {
    const samples = parseMetrics(metricsText);
    expect(samples).toHaveLength(5);
    expect(samples[0]).toEqual({
      name: "kalgateway_requests_total",
      labels: { status: "200" },
      value: 4,
    });
  });

  it("adds up every series of a metric", () => {
    expect(total(parseMetrics(metricsText), "kalgateway_requests_total")).toBe(5);
  });

  it("adds up only the series whose labels match", () => {
    const samples = parseMetrics(metricsText);
    expect(totalWhere(samples, "kalgateway_requests_total", { status: "500" })).toBe(1);
    expect(totalWhere(samples, "kalgateway_requests_total", { status: "404" })).toBe(0);
  });

  it("skips comments and lines it cannot read", () => {
    expect(parseMetrics("# a comment\nnot a sample\n")).toHaveLength(0);
  });
});
