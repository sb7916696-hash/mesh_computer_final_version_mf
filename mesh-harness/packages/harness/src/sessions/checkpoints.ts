/**
 * Content-addressed checkpoint store (spec 11 / master §7.1 step 4 + §10.2
 * /revert): before a mutating tool executes, its target file is snapshotted to
 * a blob under `checkpoints\<sessionId>\<ckptId>\blobs\<sha256[:2]>\<sha256>`
 * with a manifest `{files: [{path, sha256|null(absent), skipped?}]}` recorded in
 * SQLite. Revert restores the manifest's exact bytes, deletes files that did
 * not exist at snapshot time, and recreates missing parent dirs. Blobs dedupe
 * by hash within a checkpoint.
 */
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import crypto from "node:crypto";
import type { SessionStore } from "./sqlite-store.js";

export const GUARD_MAX_BYTES = 50 * 1024 * 1024;

export interface CheckpointManifestFile {
  /** absolute, forward-slash-normalized path (as snapshotted) */
  path: string;
  /** blob sha256 (hex) when the file existed; omitted never happens — use `absent` */
  sha256?: string;
  /** file did not exist at snapshot time → revert deletes it */
  absent?: boolean;
  /** file skipped (> 50 MB or unreadable): revert leaves it untouched */
  skipped?: string;
}

export interface CheckpointManifest {
  ckptId: string;
  turnId: number;
  workspaceRoot: string;
  createdAt: number;
  files: CheckpointManifestFile[];
}

export function sha256Hex(data: Buffer): string {
  return crypto.createHash("sha256").update(data).digest("hex");
}

/** Absolute forward-slash normalization used for manifest paths and comparisons. */
function normAbs(p: string): string {
  return path.resolve(p).split("\\").join("/");
}

export interface TurnCheckpointerOptions {
  store: SessionStore;
  sessionId: string;
  workspaceRoot: string;
  /** content-addressed blob root; defaults to <store.parentDir>/checkpoints/<sessionId> */
  blobsDir?: string;
}

export class TurnCheckpointer {
  private readonly store: SessionStore;
  readonly sessionId: string;
  readonly workspaceRoot: string;
  private readonly root: string;
  /** last snapshot manifest per ckptId (avoids re-reading for dedupe within a turn) */
  private readonly manifests = new Map<string, Map<string, CheckpointManifestFile>>();
  /** note returned by the last snapshot (big-file refusal etc.) */
  lastSnapshotNote: string | null = null;

  constructor(opts: TurnCheckpointerOptions) {
    this.store = opts.store;
    this.sessionId = opts.sessionId;
    this.workspaceRoot = opts.workspaceRoot;
    // An in-memory database has no folder of its own, and these must not land in the current one.
    const dataDir = opts.store.dbPath === ":memory:" ? os.tmpdir() : path.dirname(opts.store.dbPath);
    this.root = opts.blobsDir ?? path.join(dataDir, "checkpoints", opts.sessionId);
  }

  /** Absolute directory holding this session's blobs. */
  get dir(): string {
    return this.root;
  }

  /** Underlying session store (child loops build namespaced checkpointers from it, spec 5). */
  storeOf(): SessionStore {
    return this.store;
  }

  private ckptDir(ckptId: string): string {
    return path.join(this.root, ckptId, "blobs");
  }

  /**
   * Snapshots one target file for this mutating call into checkpoint
   * `t<turnId>` (one manifest per turn; first call creates it). Idempotent
   * within the turn — a file's bytes are hashed and deduped.
   */
  snapshotCall(turnId: number, targetFilePath: string | undefined): CheckpointManifestFile | null {
    this.lastSnapshotNote = null;
    if (targetFilePath === undefined) return null;
    // workspace-relative targets resolve against the workspace root (not cwd)
    const abs = normAbs(
      path.isAbsolute(targetFilePath) ? targetFilePath : path.resolve(this.workspaceRoot, targetFilePath),
    );
    const ckptId = "t" + turnId;
    let files = this.manifests.get(ckptId);
    const entry: CheckpointManifestFile = { path: abs };
    if (files === undefined) {
      files = new Map();
      this.manifests.set(ckptId, files);
    } else if (files.has(abs)) {
      return files.get(abs) ?? null; // already snapshotted this turn
    }
    try {
      const st = fs.statSync(abs);
      if (!st.isFile()) {
        entry.skipped = "not a regular file";
      } else if (st.size > GUARD_MAX_BYTES) {
        entry.skipped = "file too large to checkpoint (>50MB)";
      } else {
        const bytes = fs.readFileSync(abs);
        const sha = sha256Hex(bytes);
        entry.sha256 = sha;
        const blob = path.join(this.ckptDir(ckptId), sha.slice(0, 2), sha);
        if (!fs.existsSync(blob)) {
          fs.mkdirSync(path.dirname(blob), { recursive: true });
          fs.writeFileSync(blob, bytes);
        }
      }
    } catch (e) {
      const err = e as NodeJS.ErrnoException;
      if (err.code === "ENOENT") entry.absent = true;
      else { entry.skipped = "unreadable: " + err.message; }
    }
    files.set(abs, entry);
    this.persist(ckptId, turnId, [...files.values()]);
    return entry;
  }

  private persist(ckptId: string, turnId: number, files: CheckpointManifestFile[]): void {
    const manifest: CheckpointManifest = {
      ckptId,
      turnId,
      workspaceRoot: this.workspaceRoot,
      createdAt: Date.now(),
      files,
    };
    this.store.saveCheckpoint(this.sessionId, ckptId, String(turnId), JSON.stringify(manifest), manifest.createdAt);
  }

  listTurnCheckpoints(): CheckpointManifest[] {
    return this.store.listCheckpoints(this.sessionId).map((row) => JSON.parse(row.manifest_json) as CheckpointManifest);
  }

  private loadManifest(ckptId: string): CheckpointManifest {
    const row = this.store.listCheckpoints(this.sessionId).find((c) => c.ckpt_id === ckptId);
    if (!row) throw new Error("no checkpoint \"" + ckptId + "\" for session " + this.sessionId);
    return JSON.parse(row.manifest_json) as CheckpointManifest;
  }

  /**
   * Reverts the workspace to a checkpoint (spec 11 revert flow): exact bytes
   * from verified blobs; absent-at-snapshot files deleted; parents recreated.
   * Returns per-file action counts. Throws on hash mismatch or missing blob.
   */
  revertTo(ckptId: string): { restored: string[]; deleted: string[]; skipped: string[] } {
    const manifest = this.loadManifest(ckptId);
    const restored: string[] = [];
    const deleted: string[] = [];
    const skipped: string[] = [];
    for (const file of manifest.files) {
      if (file.skipped !== undefined) {
        skipped.push(file.path);
        continue;
      }
      if (file.absent === true) {
        if (fs.existsSync(file.path)) {
          fs.rmSync(file.path, { force: true });
        }
        deleted.push(file.path);
        continue;
      }
      const sha = file.sha256;
      if (sha === undefined) {
        skipped.push(file.path);
        continue;
      }
      const blob = path.join(this.ckptDir(this.ensureBlobHome(ckptId)), sha.slice(0, 2), sha);
      if (!fs.existsSync(blob)) throw new Error("checkpoint blob missing for " + file.path);
      const bytes = fs.readFileSync(blob);
      if (sha256Hex(bytes) !== sha) throw new Error("blob hash mismatch for " + file.path);
      fs.mkdirSync(path.dirname(file.path), { recursive: true });
      // exact bytes restored — no encoding round-trip (spec gate: byte-exact)
      fs.writeFileSync(file.path, bytes);
      restored.push(file.path);
    }
    // Files created AFTER the target checkpoint (registered absent-at-snapshot
    // in any later manifest) must be removed — revert means "back to t<n>"
    // even when those files belong to other turns (spec 11 gate).
    const restoredSet = new Set(restored);
    const laterCreates = new Set<string>();
    for (const row of this.store.listCheckpoints(this.sessionId)) {
      if (row.ckpt_id === ckptId) continue;
      const m = JSON.parse(row.manifest_json) as CheckpointManifest;
      if (m.createdAt <= manifest.createdAt) continue; // only later checkpoints count
      for (const f of m.files) {
        if (f.absent === true && !restoredSet.has(f.path)) laterCreates.add(f.path);
      }
    }
    for (const p of laterCreates) {
      if (fs.existsSync(p)) {
        fs.rmSync(p, { force: true });
        deleted.push(p);
      }
    }
    return { restored, deleted, skipped };
  }

  /**
   * The manifest is authoritative for the blob home (same sessionId dir), but
   * the checkpointer instance may have been constructed after the fact.
   */
  private ensureBlobHome(ckptId: string): string {
    return ckptId;
  }
}
