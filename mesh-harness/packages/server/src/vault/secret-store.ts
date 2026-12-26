/**
 * Secret storage contract (spec 15 / master §9). Backends are swappable so
 * tests never touch a real OS credential store.
 */
export type StorageBackend = "os-keyring" | "encrypted-file";

export interface VaultEntry {
  keyId: string;
  updatedAt: number;
  hint: string;
  storageBackend: StorageBackend;
}

export interface VaultWriteResult {
  keyId: string;
  configured: true;
  hint: string;
  storageBackend: StorageBackend;
}

export interface SecretStore {
  readonly backend: StorageBackend;
  /** Whether this backend can accept writes right now. */
  available(): Promise<boolean>;
  write(keyId: string, secret: string): Promise<VaultWriteResult>;
  read(keyId: string): Promise<string | null>;
  delete(keyId: string): Promise<boolean>;
  list(): Promise<VaultEntry[]>;
}

/** Vault cannot persist because every backend is unavailable/locked. */
export class VaultUnavailableError extends Error {
  readonly code = "VAULT_UNAVAILABLE";
  constructor(message: string) {
    super(message);
    this.name = "VaultUnavailableError";
  }
}

/** Backend is present but locked (missing passphrase / keyring denied). */
export class VaultLockedError extends Error {
  readonly code = "VAULT_LOCKED";
  constructor(message: string) {
    super(message);
    this.name = "VaultLockedError";
  }
}

export function maskHint(secret: string): string {
  if (typeof secret !== "string" || secret.length === 0) return "****";
  if (secret.length < 8) return secret.slice(0, 1) + "***";
  return secret.slice(0, 4) + "..." + secret.slice(-4);
}
