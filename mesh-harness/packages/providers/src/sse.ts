/**
 * Shared text/event-stream reader used by the SSE-based adapters.
 * Tolerant to keep-alive comments (`:`), multiline `data:` fields, `\r\n`.
 */
import {
  ProviderRequestError,
  classifyProviderBody,
  classifyProviderStatus,
  parseRetryAfterMs,
  parseResetAt,
} from "./types.js";

export interface SseChunk {
  event?: string;
  data: string;
}

const DECODER = new TextDecoder();

export async function* readSseStream(
  body: ReadableStream<Uint8Array>,
  signal?: AbortSignal,
): AsyncGenerator<SseChunk, void, unknown> {
  const decoderStream = body.pipeThrough(
    new TransformStream<Uint8Array, string>({
      transform(chunk, controller) {
        controller.enqueue(DECODER.decode(chunk, { stream: true }));
      },
    }),
  );
  const reader = decoderStream.getReader();

  let buffer = "";
  try {
    while (true) {
      if (signal?.aborted) throw new DOMException("Aborted", "AbortError");
      const { done, value } = await reader.read();
      if (done) break;
      buffer += value;

      let sep = findSeparator(buffer);
      while (sep !== -1) {
        const raw = buffer.slice(0, sep.start);
        buffer = buffer.slice(sep.next);
        const chunk = parseBlock(raw);
        if (chunk !== null) yield chunk;
        sep = findSeparator(buffer);
      }
    }
    if (buffer.trim().length > 0) {
      const chunk = parseBlock(buffer);
      if (chunk !== null) yield chunk;
    }
  } finally {
    try {
      reader.releaseLock();
    } catch {
      /* stream already closed */
    }
  }
}

function findSeparator(buf: string): { start: number; next: number } | -1 {
  const lflf = buf.indexOf("\n\n");
  const crlf = buf.indexOf("\r\n\r\n");
  if (lflf === -1 && crlf === -1) return -1;
  if (crlf !== -1 && (lflf === -1 || crlf < lflf)) return { start: crlf, next: crlf + 4 };
  return { start: lflf, next: lflf + 2 };
}

function parseBlock(raw: string): SseChunk | null {
  let event: string | undefined;
  const dataLines: string[] = [];
  for (const lineRaw of raw.split(/\r?\n/)) {
    if (lineRaw.startsWith(":")) continue; // comment / keep-alive
    const colon = lineRaw.indexOf(":");
    if (colon === -1) continue;
    const field = lineRaw.slice(0, colon).trim();
    let value = lineRaw.slice(colon + 1);
    if (value.startsWith(" ")) value = value.slice(1);
    if (field === "event") event = value;
    else if (field === "data") dataLines.push(value);
  }
  if (dataLines.length === 0) return null;
  return { event, data: dataLines.join("\n") };
}

/**
 * Cheap authenticated probe for testConnection (GET models list).
 */
export async function probeOpenAIStyle(modelsUrl: string, headers: Record<string, string>): Promise<Response> {
  return fetch(modelsUrl, {
    headers: { ...headers, accept: "application/json" },
    signal: AbortSignal.timeout(5000),
  });
}

/** NDJSON reader (Ollama /api/chat style). */
export async function* readNdjsonStream(
  body: ReadableStream<Uint8Array>,
  signal?: AbortSignal,
): AsyncGenerator<unknown, void, unknown> {
  const reader = body
    .pipeThrough(
      new TransformStream<Uint8Array, string>({
        transform(chunk, controller) {
          controller.enqueue(DECODER.decode(chunk, { stream: true }));
        },
      }),
    )
    .getReader();
  let buffer = "";
  try {
    while (true) {
      if (signal?.aborted) throw new DOMException("Aborted", "AbortError");
      const { done, value } = await reader.read();
      if (done) break;
      buffer += value;
      let nl = buffer.indexOf("\n");
      while (nl !== -1) {
        const line = buffer.slice(0, nl).trim();
        buffer = buffer.slice(nl + 1);
        if (line.length > 0) yield JSON.parse(line) as unknown;
        nl = buffer.indexOf("\n");
      }
    }
    const tail = buffer.trim();
    if (tail.length > 0) yield JSON.parse(tail) as unknown;
  } finally {
    try {
      reader.releaseLock();
    } catch {
      /* stream already closed */
    }
  }
}

/**
 * Response guard: converts non-2xx into ProviderRequestError with a mapped
 * kind (status-classified, refined by body keywords) and Retry-After hint.
 * Returns the response body text on success.
 */
export async function expectOk(res: Response, defaultDetail: string): Promise<string> {
  if (res.ok) return "";
  const bodyText = await res.text().catch(() => "");
  // Google states its delay in the body: "retryDelay": "31s".
  const bodyDelay = /"retryDelay"\s*:\s*"(\d+(?:\.\d+)?)s"/.exec(bodyText)?.[1];
  const retryAfterMs = parseRetryAfterMs(res.headers.get("retry-after") ?? undefined)
    ?? (bodyDelay !== undefined ? Math.ceil(Number(bodyDelay) * 1000) : undefined);
  const kind = classifyProviderBody(classifyProviderStatus(res.status), bodyText);
  throw new ProviderRequestError({
    kind,
    status: res.status,
    retryAfterMs,
    resetAt: parseResetAt(res.headers, bodyText),
    detail: bodyText || defaultDetail,
  });
}
