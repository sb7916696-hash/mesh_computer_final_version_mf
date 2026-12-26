/**
 * Canonical, provider-neutral message blocks.
 *
 * Source of truth: docs/spec/providers.md + master prompt §8.1 — SQLite stores
 * `blocks_json` in this shape so sessions can switch providers mid-session
 * (anthropic → openai → ollama) without schema crashes. Every adapter maps
 * from/to these blocks; nothing provider-specific is ever persisted.
 */
import { z } from "zod";

export const TextSchema = z.object({ kind: z.literal("text"), text: z.string() });

export const ThinkingSchema = z.object({
  kind: z.literal("thinking"),
  text: z.string(),
  /** provider attestation; replayed verbatim to the SAME provider, stripped cross-provider */
  signature: z.string().optional(),
});

export const ImageSchema = z.object({
  kind: z.literal("image"),
  mediaType: z.enum(["image/png", "image/jpeg", "image/webp"]),
  /** base64, no data: prefix */
  data64: z.string(),
});

export const ToolUseSchema = z.object({
  kind: z.literal("tool_use"),
  toolUseId: z.string().min(1),
  toolName: z.string().min(1),
  input: z.unknown(),
  /** provider attestation on the call (Gemini thought signature); same-provider replay only */
  signature: z.string().optional(),
});

export const ToolResultContentSchema = z.union([TextSchema, ImageSchema]);

export const ToolResultSchema = z.object({
  kind: z.literal("tool_result"),
  toolUseId: z.string().min(1),
  content: z.array(ToolResultContentSchema),
  isError: z.boolean().optional(),
  meta: z.record(z.string(), z.unknown()).optional(),
});

export const BlockSchema = z.discriminatedUnion("kind", [
  TextSchema,
  ThinkingSchema,
  ImageSchema,
  ToolUseSchema,
  ToolResultSchema,
]);

export const RoleSchema = z.enum(["user", "assistant", "system"]);

export const MessageSchema = z.object({
  id: z.string().min(1),
  role: RoleSchema,
  blocks: z.array(BlockSchema),
  meta: z.record(z.string(), z.unknown()).optional(),
});

export type TextBlock = z.infer<typeof TextSchema>;
export type ThinkingBlock = z.infer<typeof ThinkingSchema>;
export type ImageBlock = z.infer<typeof ImageSchema>;
export type ToolUseBlock = z.infer<typeof ToolUseSchema>;
export type ToolResultBlock = z.infer<typeof ToolResultSchema>;
export type Block = z.infer<typeof BlockSchema>;
export type Role = z.infer<typeof RoleSchema>;
export type CanonicalMessage = z.infer<typeof MessageSchema>;
