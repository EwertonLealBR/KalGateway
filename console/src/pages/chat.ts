type Chunk = {
  choices?: { delta?: { content?: string }; message?: { content?: string } }[];
  usage?: { prompt_tokens?: number; completion_tokens?: number };
  error?: unknown;
};

export async function readChat(response: Response, stream: boolean, push: (chunk: Chunk) => void) {
  if (!response.ok) {
    const data = await response.json().catch(() => null);
    const code = data?.error?.code;
    if (code === "budget_exceeded") throw Error("Spending limit reached.");
    const messages: Record<number, string> = {
      401: "Check the caller key or upstream credentials.",
      403: "The caller key or policy does not allow this request.",
      429: "Request limit reached.",
      502: "Check the provider address, credentials and installed model.",
      504: "The upstream request timed out.",
    };
    throw Error(messages[response.status] ?? "Request failed (HTTP " + response.status + ").");
  }
  if (!stream) {
    push(await response.json());
    return;
  }
  if (!response.body) throw Error("Empty stream.");
  const reader = response.body.pipeThrough(new TextDecoderStream()).getReader();
  let buffer = "";
  let complete = false;
  try {
    while (true) {
      const { done, value } = await reader.read();
      if (done) break;
      const events = (buffer + value).split(/\r?\n\r?\n/);
      buffer = events.pop()!;
      for (const event of events) {
        const data = event
          .split(/\r?\n/)
          .filter((line) => line.startsWith("data:"))
          .map((line) => line.slice(5).trim())
          .join("\n");
        if (!data) continue;
        if (data === "[DONE]") {
          complete = true;
          continue;
        }
        const chunk: Chunk = JSON.parse(data);
        if (chunk.error || complete) throw Error("Unexpected stream event.");
        push(chunk);
      }
      if (buffer.length > 1_048_576) throw Error("Stream event too large.");
    }
    if (!complete) throw Error("Stream ended before completion.");
  } finally {
    await reader.cancel().catch(() => {});
  }
}
