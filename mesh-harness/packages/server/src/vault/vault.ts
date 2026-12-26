/**
 * Vault facade (spec 15 / master §9): OS keyring first, encrypted file
 * fallback. Secrets are read into memory only at outbound-adapter call time;
 * this module never returns raw values to HTTP callers (hints only).
 */
import fs from "node:fs";
import path from "node:path";
import {
  VaultUnavailableError,
  type SecretStore,
  type StorageBackend,
  type VaultEntry,
  type VaultWriteResult,
} from "./secret-store.js";
import { EncryptedFileStore } from "./encrypted-file.js";
import { KeyringStore } from "./keyring.js";
import { globalRedactor } from "./redactor.js";
import { defaultDataDir, sanitizeChildEnv } from "@harness-studio/harness";

export interface VaultOptions {
  /** App data root (default: HARNESS_DATA_DIR or ~/.harness/data). */
  dataDir?: string;
  /** Passphrase for vault.enc (default: HARNESS_VAULT_PASSPHRASE). */
  passphrase?: string;
  /** Explicit `vault.enc` path (default: HARNESS_VAULT_PATH or <dataDir>/vault.enc). */
  filePath?: string;
  /** Injectable backends (tests). `null` disables the backend. */
  keyring?: SecretStore | null;
  fileStore?: SecretStore | null;
  /** Skip the OS keyring entirely (containers/CI). */
  disableKeyring?: boolean;
}

export interface VaultStatus {
  keyring: boolean;
  encryptedFile: boolean;
  fileLocked: boolean;
  dataDir: string;
}

export { defaultDataDir };

export class Vault {
  private readonly dataDir: string;
  private readonly keyring: SecretStore | null;
  private readonly file: SecretStore | null;
  private readonly fileLocked: boolean;

  constructor(opts: VaultOptions = {}) {
    this.dataDir = opts.dataDir ?? defaultDataDir();
    const passphrase = opts.passphrase ?? process.env.HARNESS_VAULT_PASSPHRASE;
    this.keyring = opts.keyring !== undefined
      ? opts.keyring
      : opts.disableKeyring === true
        ? null
        : new KeyringStore(path.join(this.dataDir, "vault-index.json"));
    this.fileLocked = opts.fileStore === null;
    this.file = opts.fileStore !== undefined
      ? opts.fileStore
      : new EncryptedFileStore(
          opts.filePath ?? process.env.HARNESS_VAULT_PATH ?? path.join(this.dataDir, "vault.enc"),
          passphrase,
        );
    if (passphrase) globalRedactor.addSecret(passphrase);
  }

  async status(): Promise<VaultStatus> {
    const keyringOk = this.keyring !== null && (await this.keyring.available());
    const fileOk = this.file !== null && (await this.file.available());
    return {
      keyring: keyringOk,
      encryptedFile: fileOk,
      fileLocked: !fileOk,
      dataDir: this.dataDir,
    };
  }

  /** Writes a secret; returns only keyId/hint/backend. */
  async write(keyId: string, secret: string): Promise<VaultWriteResult> {
    if (typeof secret !== "string" || secret.length === 0) {
      throw new VaultUnavailableError("Secret must be a non-empty string");
    }
    if (this.keyring !== null) {
      try {
        return await this.keyring.write(keyId, secret);
      } catch {
        /* fall through to encrypted file */
      }
    }
    if (this.file !== null) {
      try {
        return await this.file.write(keyId, secret);
      } catch (e) {
        throw new VaultUnavailableError(
          `No secret backend available (${(e as Error).message}). ` +
          "Enable the OS keyring or set HARNESS_VAULT_PASSPHRASE.",
        );
      }
    }
    throw new VaultUnavailableError(
      "No secret backend available. Enable the OS keyring or set HARNESS_VAULT_PASSPHRASE.",
    );
  }

  /** Reads a secret for outbound adapter calls only. */
  async read(keyId: string): Promise<string | null> {
    if (this.keyring !== null) {
      const secret = await this.keyring.read(keyId);
      if (secret !== null) return secret;
    }
    if (this.file !== null) {
      try {
        return await this.file.read(keyId);
      } catch {
        return null;
      }
    }
    return null;
  }

  async delete(keyId: string): Promise<boolean> {
    let removed = false;
    if (this.keyring !== null) removed = (await this.keyring.delete(keyId)) || removed;
    if (this.file !== null) {
      try {
        removed = (await this.file.delete(keyId)) || removed;
      } catch {
        /* locked file cannot be deleted */
      }
    }
    return removed;
  }

  async list(): Promise<VaultEntry[]> {
    const merged = new Map<string, VaultEntry>();
    if (this.file !== null) {
      try {
        for (const e of await this.file.list()) merged.set(e.keyId, e);
      } catch {
        /* locked file contributes nothing */
      }
    }
    if (this.keyring !== null) {
      for (const e of await this.keyring.list()) merged.set(e.keyId, e);
    }
    return [...merged.values()].sort((a, b) => b.updatedAt - a.updatedAt);
  }

  async backendFor(keyId: string): Promise<StorageBackend | null> {
    if (this.keyring !== null && (await this.keyring.read(keyId)) !== null) return "os-keyring";
    if (this.file !== null) {
      try {
        if ((await this.file.read(keyId)) !== null) return "encrypted-file";
      } catch {
        return null;
      }
    }
    return null;
  }

  /** Provider-auth context helper: never caches the returned value. */
  authContext(): { getSecret(keyId: string): Promise<string | null> } {
    return { getSecret: (keyId: string) => this.read(keyId) };
  }

  /**
   * Child-process hygiene (spec 15 §S4): delegates to the harness sanitizer so
   * there is exactly one definition of "looks like a credential" (and so the
   * vault passphrase / `HARNESS_*` internals are stripped too).
   */
  sanitizeEnv(env: NodeJS.ProcessEnv = process.env, whitelist: string[] = []): NodeJS.ProcessEnv {
    return sanitizeChildEnv({ env, allow: whitelist });
  }

  /** Ensures the data directory exists (called once at startup). */
  ensureDataDir(): void {
    fs.mkdirSync(this.dataDir, { recursive: true });
  }

  getDataDir(): string {
    return this.dataDir;
  }
}

/** In-memory backend used by tests and `--vault=memory` runs. */
export class MemorySecretStore implements SecretStore {
  readonly backend: StorageBackend;
  private readonly entries = new Map<string, { secret: string; updatedAt: number }>();

  constructor(backend: StorageBackend = "os-keyring") {
    this.backend = backend;
  }

  async available(): Promise<boolean> {
    return true;
  }

  async write(keyId: string, secret: string): Promise<VaultWriteResult> {
    this.entries.set(keyId, { secret, updatedAt: Date.now() });
    globalRedactor.addSecret(secret);
    return {
      keyId,
      configured: true,
      hint: secret.length < 8 ? "****" : secret.slice(0, 4) + "..." + secret.slice(-4),
      storageBackend: this.backend,
    };
  }

  async read(keyId: string): Promise<string | null> {
    const entry = this.entries.get(keyId);
    if (entry) globalRedactor.addSecret(entry.secret);
    return entry?.secret ?? null;
  }

  async delete(keyId: string): Promise<boolean> {
    const entry = this.entries.get(keyId);
    if (!entry) return false;
    this.entries.delete(keyId);
    globalRedactor.removeSecret(entry.secret);
    return true;
  }

  async list(): Promise<VaultEntry[]> {
    return [...this.entries.entries()]
      .map(([keyId, e]) => ({
        keyId,
        updatedAt: e.updatedAt,
        hint: e.secret.length < 8 ? "****" : e.secret.slice(0, 4) + "..." + e.secret.slice(-4),
        storageBackend: this.backend,
      }))
      .sort((a, b) => b.updatedAt - a.updatedAt);
  }
}

export { VaultUnavailableError, VaultLockedError } from "./secret-store.js";
export type { VaultEntry, VaultWriteResult, StorageBackend } from "./secret-store.js";
export { globalRedactor, Redactor } from "./redactor.js";
