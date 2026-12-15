// Just enough of the Prometheus text format for the overview figures.

export interface Sample {
  name: string;
  labels: Record<string, string>;
  value: number;
}

export function parseMetrics(text: string): Sample[] {
  const samples: Sample[] = [];
  for (const line of text.split("\n")) {
    if (line.length === 0 || line.startsWith("#")) {
      continue;
    }
    const split = line.lastIndexOf(" ");
    if (split < 0) {
      continue;
    }
    const value = Number(line.slice(split + 1));
    if (!Number.isFinite(value)) {
      continue;
    }
    const head = line.slice(0, split);
    const brace = head.indexOf("{");
    if (brace < 0) {
      samples.push({ name: head, labels: {}, value });
      continue;
    }
    const labels: Record<string, string> = {};
    const inner = head.slice(brace + 1, head.lastIndexOf("}"));
    for (const pair of inner.split(",")) {
      const equals = pair.indexOf("=");
      if (equals < 0) {
        continue;
      }
      const name = pair.slice(0, equals).trim();
      const raw = pair.slice(equals + 1).trim();
      labels[name] = raw.replace(/^"|"$/g, "");
    }
    samples.push({ name: head.slice(0, brace), labels, value });
  }
  return samples;
}

/** The total of every series of a metric. */
export function total(samples: Sample[], name: string): number {
  return samples
    .filter((sample) => sample.name === name)
    .reduce((sum, sample) => sum + sample.value, 0);
}

/** The total of the series of a metric whose labels match every given pair. */
export function totalWhere(
  samples: Sample[],
  name: string,
  match: Record<string, string>,
): number {
  return samples
    .filter(
      (sample) =>
        sample.name === name &&
        Object.entries(match).every(([key, value]) => sample.labels[key] === value),
    )
    .reduce((sum, sample) => sum + sample.value, 0);
}
