/**
 * OS credential-store backend (spec 15 §9.2): @napi-rs/keyring under service
 * "HarnessStudio", account keyId. Windows Credential Manager / macOS Keychain /
 * Linux Secret Service.
 *
 * Keyrings cannot enumerate entries, so a non-secret index (keyId + masked hint
 * + timestamp) is kept beside the vault for GET /api/vault/keys.
 */
import fs from "node:fs";
import path from "node:path";
import { AsyncEntry } from "@napi-rs/keyring";
import {
  maskHint,
  VaultUnavailableError,
  type SecretStore,
  type StorageBackend,
  type VaultEntry,
  type VaultWriteResult,
} from "./secret-store.js";
import { globalRedactor } from "./redactor.js";

export const KEYRING_SERVICE = "HarnessStudio";

interface IndexEntry {
  keyId: string;
  hint: string;
  updatedAt: number;
}

interface IndexDoc {
  version: 1;
  entries: Record<string, IndexEntry>;
}

export class KeyringStore implements SecretStore {
  readonly backend: StorageBackend = "os-keyring";
  private readonly indexPath: string;
  private index: IndexDoc | null = null;

  constructor(indexPath: string) {
    this.indexPath = indexPath;
  }

  async available(): Promise<boolean> {
    return true;
  }

  private loadIndex(): IndexDoc {
    if (this.index !== null) return this.index;
    try {
      if (fs.existsSync(this.indexPath)) {
        const parsed = JSON.parse(fs.readFileSync(this.indexPath, "utf-8")) as IndexDoc;
        this.index = { version: 1, entries: parsed.entries ?? {} };
      } else {
        this.index = { version: 1, entries: {} };
      }
    } catch {
      this.index = { version: 1, entries: {} };
    }
    return this.index;
  }

  private saveIndex(): void {
    if (this.index === null) return;
    try {
      fs.mkdirSync(path.dirname(this.indexPath), { recursive: true });
      const tmp = `${this.indexPath}.${process.pid}.tmp`;
      fs.writeFileSync(tmp, JSON.stringify(this.index, null, 2), { mode: 0o600 });
      fs.renameSync(tmp, this.indexPath);
    } catch {
      /* listing degrades, secrets are unaffected */
    }
  }

  async write(keyId: string, secret: string): Promise<VaultWriteResult> {
    try {
      const entry = new AsyncEntry(KEYRING_SERVICE, keyId);
      await entry.setPassword(secret);
    } catch (e) {
      throw new VaultUnavailableError(`OS keyring write failed: ${(e as Error).message}`);
    }
    const index = this.loadIndex();
    index.entries[keyId] = { keyId, hint: maskHint(secret), updatedAt: Date.now() };
    this.saveIndex();
    globalRedactor.addSecret(secret);
    return { keyId, configured: true, hint: maskHint(secret), storageBackend: this.backend };
  }

  async read(keyId: string): Promise<string | null> {
    try {
      const entry = new AsyncEntry(KEYRING_SERVICE, keyId);
      const secret = await entry.getPassword();
      if (secret !== null && secret !== undefined) globalRedactor.addSecret(secret);
      return secret ?? null;
    } catch {
      return null;
    }
  }

  async delete(keyId: string): Promise<boolean> {
    let removed = false;
    try {
      const entry = new AsyncEntry(KEYRING_SERVICE, keyId);
      removed = await entry.deletePassword();
    } catch {
      removed = false;
    }
    const index = this.loadIndex();
    if (index.entries[keyId] !== undefined) {
      delete index.entries[keyId];
      this.saveIndex();
      removed = true;
    }
    return removed;
  }

  async list(): Promise<VaultEntry[]> {
    const index = this.loadIndex();
    return Object.values(index.entries)
      .map((e) => ({ ...e, storageBackend: this.backend }))
      .sort((a, b) => b.updatedAt - a.updatedAt);
  }
}
