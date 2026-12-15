// Small display helpers shared by the pages.

import { ApiError } from "./api";

export function errorMessage(err: unknown): string {
  if (err instanceof ApiError) {
    return err.message;
  }
  if (err instanceof Error) {
    return err.message;
  }
  return String(err);
}

const NUMBER = new Intl.NumberFormat("en-US");

export function formatNumber(value: number): string {
  return NUMBER.format(value);
}

/** USD micros as dollars, with enough places to show a fraction of a cent. */
export function formatCost(micros: number | null): string {
  if (micros === null) {
    return "—";
  }
  const dollars = micros / 1_000_000;
  if (dollars === 0) {
    return "$0.00";
  }
  return "$" + (dollars < 0.01 ? dollars.toFixed(6) : dollars.toFixed(2));
}

export function formatTime(iso: string | null): string {
  if (!iso) {
    return "—";
  }
  const date = new Date(iso);
  if (Number.isNaN(date.getTime())) {
    return iso;
  }
  return date.toLocaleString(undefined, {
    year: "numeric",
    month: "short",
    day: "2-digit",
    hour: "2-digit",
    minute: "2-digit",
    second: "2-digit",
  });
}

export function formatText(value: string | null | undefined): string {
  return value === null || value === undefined || value === "" ? "—" : value;
}

export function formatList(values: string[] | null | undefined): string {
  return values && values.length > 0 ? values.join(", ") : "all";
}

/** Read a field of a spec document without trusting its shape. */
export function specText(spec: Record<string, unknown>, field: string): string {
  const value = spec[field];
  if (value === null || value === undefined) {
    return "—";
  }
  if (typeof value === "string") {
    return value;
  }
  if (typeof value === "number" || typeof value === "boolean") {
    return String(value);
  }
  return JSON.stringify(value);
}
