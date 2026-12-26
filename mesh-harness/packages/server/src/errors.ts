/**
 * Transport-level error helpers (spec 14): a single JSON error envelope
 * `{ error: { code, message, details? } }` plus zod parse wrappers so every
 * route reports validation problems as 400s instead of Fastify internals.
 */
import type { FastifyReply } from "fastify";
import { ZodError, type ZodType } from "zod";

export interface ApiErrorBody {
  error: {
    code: string;
    message: string;
    details?: unknown;
  };
}

export class ApiError extends Error {
  readonly statusCode: number;
  readonly code: string;
  readonly details?: unknown;

  constructor(statusCode: number, code: string, message: string, details?: unknown) {
    super(message);
    this.name = "ApiError";
    this.statusCode = statusCode;
    this.code = code;
    this.details = details;
  }

  body(): ApiErrorBody {
    return {
      error: {
        code: this.code,
        message: this.message,
        ...(this.details !== undefined ? { details: this.details } : {}),
      },
    };
  }
}

export const badRequest = (message: string, details?: unknown): ApiError =>
  new ApiError(400, "request.invalid", message, details);

export const notFound = (message: string, details?: unknown): ApiError =>
  new ApiError(404, "not_found", message, details);

export const conflict = (code: string, message: string, details?: unknown): ApiError =>
  new ApiError(409, code, message, details);

export const unauthorized = (message = "Missing or invalid bearer token"): ApiError =>
  new ApiError(401, "auth.unauthorized", message);

export const forbidden = (message: string): ApiError =>
  new ApiError(403, "auth.forbidden", message);

export const unavailable = (code: string, message: string, details?: unknown): ApiError =>
  new ApiError(503, code, message, details);

function zodDetails(error: ZodError): Array<{ path: string; message: string }> {
  return error.issues.map((issue) => ({
    path: issue.path.map(String).join("."),
    message: issue.message,
  }));
}

function parseWith<T>(schema: ZodType<T>, value: unknown, where: string): T {
  const result = schema.safeParse(value);
  if (!result.success) {
    throw badRequest(`Invalid ${where}`, zodDetails(result.error));
  }
  return result.data;
}

export function parseBody<T>(schema: ZodType<T>, body: unknown): T {
  return parseWith(schema, body ?? {}, "request body");
}

export function parseQuery<T>(schema: ZodType<T>, query: unknown): T {
  return parseWith(schema, query ?? {}, "query parameters");
}

export function parseParams<T>(schema: ZodType<T>, params: unknown): T {
  return parseWith(schema, params ?? {}, "path parameters");
}

/**
 * Sends a response through its contract schema. A mismatch is a server bug
 * (500) — the contract test suite depends on this being loud.
 */
export function sendParsed<T>(
  reply: FastifyReply,
  schema: ZodType<T>,
  value: T | unknown,
  statusCode = 200,
): FastifyReply {
  const result = schema.safeParse(value);
  if (!result.success) {
    throw new ApiError(500, "internal.contract", "Response failed its contract schema", zodDetails(result.error));
  }
  return reply.code(statusCode).send(result.data);
}
