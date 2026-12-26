/**
 * Encrypted-file vault fallback (spec 15 §9.3): AES-256-GCM with a random
 * 96-bit IV per write and a 128-bit auth tag; key derived via scrypt
 * (N=2^17, r=8, p=1) from HARNESS_VAULT_PASSPHRASE and a per-file 32-byte salt.
 *
 * Layout: "HSVLT1" | version(1) | salt(32) | iv(12) | ciphertext | tag(16)
 */
import crypto from "node:crypto";
import fs from "node:fs";
import path from "node:path";
import { spawnSync } from "node:child_process";
import {
  maskHint,
  VaultLockedError,
  type SecretStore,
  type StorageBackend,
  type VaultEntry,
  type VaultWriteResult,
} from "./secret-store.js";
import { globalRedactor } from "./redactor.js";

const MAGIC = Buffer.from("HSVLT1", "ascii");
const VERSION = 1;
const SALT_LEN = 32;
const IV_LEN = 12;
const TAG_LEN = 16;
const KEY_LEN = 32;
const SCRYPT = { N: 1 << 17, r: 8, p: 1, maxmem: 256 * 1024 * 1024 };

interface FileEntry {
  secret: string;
  updatedAt: number;
}

interface FileDoc {
  entries: Record<string, FileEntry>;
}

function scryptAsync(passphrase: string, salt: Buffer): Promise<Buffer> {
  return new Promise((resolve, reject) => {
    crypto.scrypt(passphrase, salt, KEY_LEN, SCRYPT, (err, key) => {
      if (err) reject(err);
      else resolve(key);
    });
  });
}

function hardenAcl(file: string): void {
  try {
    if (process.platform === "win32") {
      const user = process.env.USERNAME ?? process.env.USER;
      if (user) {
        spawnSync("icacls", [file, "/inheritance:r", "/grant:r", `${user}:(R,W)`], { stdio: "ignore", windowsHide: true });
      }
    } else {
      fs.chmodSync(file, 0o600);
    }
  } catch {
    /* ACL hardening is best-effort; the payload is encrypted regardless */
  }
}

export class EncryptedFileStore implements SecretStore {
  readonly backend: StorageBackend = "encrypted-file";
  private readonly file: string;
  private readonly passphrase?: string;
  private cache: FileDoc | null = null;
  private key: Buffer | null = null;
  private salt: Buffer | null = null;

  constructor(file: string, passphrase?: string) {
    this.file = file;
    this.passphrase = passphrase;
  }

  async available(): Promise<boolean> {
    return typeof this.passphrase === "string" && this.passphrase.length > 0;
  }

  private requirePassphrase(): string {
    if (!this.passphrase) {
      throw new VaultLockedError(
        "Encrypted-file vault is locked: set HARNESS_VAULT_PASSPHRASE (or enable the OS keyring).",
      );
    }
    return this.passphrase;
  }

  private async load(): Promise<FileDoc> {
    if (this.cache !== null) return this.cache;
    if (!fs.existsSync(this.file)) {
      this.cache = { entries: {} };
      return this.cache;
    }
    const buf = fs.readFileSync(this.file);
    if (buf.length < MAGIC.length + 1 + SALT_LEN + IV_LEN + TAG_LEN || !buf.subarray(0, MAGIC.length).equals(MAGIC)) {
      throw new VaultLockedError("vault.enc is corrupt or not a THE-VEL vault file");
    }
    const version = buf[MAGIC.length];
    if (version !== VERSION) throw new VaultLockedError(`vault.enc version ${version} is not supported`);
    let off = MAGIC.length + 1;
    const salt = buf.subarray(off, off + SALT_LEN);
    off += SALT_LEN;
    const iv = buf.subarray(off, off + IV_LEN);
    off += IV_LEN;
    const tag = buf.subarray(buf.length - TAG_LEN);
    const ciphertext = buf.subarray(off, buf.length - TAG_LEN);

    const passphrase = this.requirePassphrase();
    const key = await scryptAsync(passphrase, salt);
    let plaintext: Buffer;
    try {
      const decipher = crypto.createDecipheriv("aes-256-gcm", key, iv);
      decipher.setAuthTag(tag);
      plaintext = Buffer.concat([decipher.update(ciphertext), decipher.final()]);
    } catch {
      throw new VaultLockedError("vault.enc authentication failed (wrong passphrase or tampered file)");
    }
    const parsed = JSON.parse(plaintext.toString("utf-8")) as FileDoc;
    this.cache = { entries: parsed.entries ?? {} };
    this.key = key;
    this.salt = Buffer.from(salt);
    globalRedactor.addSecrets(Object.values(this.cache.entries).map((e) => e.secret));
    return this.cache;
  }

  private async save(): Promise<void> {
    if (this.cache === null) return;
    const passphrase = this.requirePassphrase();
    if (this.key === null || this.salt === null) {
      this.salt = crypto.randomBytes(SALT_LEN);
      this.key = await scryptAsync(passphrase, this.salt);
    }
    const iv = crypto.randomBytes(IV_LEN);
    const plaintext = Buffer.from(JSON.stringify(this.cache), "utf-8");
    const cipher = crypto.createCipheriv("aes-256-gcm", this.key, iv);
    const ciphertext = Buffer.concat([cipher.update(plaintext), cipher.final()]);
    const tag = cipher.getAuthTag();
    const out = Buffer.concat([MAGIC, Buffer.from([VERSION]), this.salt, iv, ciphertext, tag]);

    fs.mkdirSync(path.dirname(this.file), { recursive: true });
    const tmp = `${this.file}.${process.pid}.${Date.now()}.tmp`;
    fs.writeFileSync(tmp, out, { mode: 0o600 });
    hardenAcl(tmp);
    fs.renameSync(tmp, this.file);
    hardenAcl(this.file);
  }

  async write(keyId: string, secret: string): Promise<VaultWriteResult> {
    this.requirePassphrase();
    const doc = await this.load();
    doc.entries[keyId] = { secret, updatedAt: Date.now() };
    await this.save();
    globalRedactor.addSecret(secret);
    return { keyId, configured: true, hint: maskHint(secret), storageBackend: this.backend };
  }

  async read(keyId: string): Promise<string | null> {
    const doc = await this.load();
    const entry = doc.entries[keyId];
    if (!entry) return null;
    globalRedactor.addSecret(entry.secret);
    return entry.secret;
  }

  async delete(keyId: string): Promise<boolean> {
    const doc = await this.load();
    const entry = doc.entries[keyId];
    if (!entry) return false;
    delete doc.entries[keyId];
    await this.save();
    globalRedactor.removeSecret(entry.secret);
    return true;
  }

  async list(): Promise<VaultEntry[]> {
    const doc = await this.load();
    return Object.entries(doc.entries)
      .map(([keyId, e]) => ({
        keyId,
        updatedAt: e.updatedAt,
        hint: maskHint(e.secret),
        storageBackend: this.backend,
      }))
      .sort((a, b) => b.updatedAt - a.updatedAt);
  }
}
