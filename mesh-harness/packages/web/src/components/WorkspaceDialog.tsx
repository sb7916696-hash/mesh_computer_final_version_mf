/**
 * Choosing the folder to work in: type a path, pick a recent one, or browse. A folder
 * that doesn't exist yet can be created here, rather than the switch quietly failing
 * and the work carrying on in the old folder.
 */
import { useEffect, useState } from "react";
import type { WorkspaceBrowseResponse } from "@harness-studio/shared";
import { api } from "../lib/api";
import { useApp } from "../store/app";
import { Icon } from "./icons";

const LIST_ROW =
  "flex w-full items-center gap-1.5 rounded-sm px-1 py-0.5 text-left font-mono text-[11px] text-muted hover:bg-surface-2 hover:text-fg";

export function WorkspaceDialog() {
  const open = useApp((s) => s.workspaceDialogOpen);
  const setOpen = useApp((s) => s.setWorkspaceDialogOpen);
  const workspace = useApp((s) => s.workspace);
  const switchWorkspace = useApp((s) => s.switchWorkspace);
  const [path, setPath] = useState("");
  const [busy, setBusy] = useState(false);
  const [missing, setMissing] = useState(false);
  const [recent, setRecent] = useState<string[]>([]);
  const [browse, setBrowse] = useState<WorkspaceBrowseResponse | null>(null);

  useEffect(() => {
    if (!open) return;
    setPath(workspace?.path ?? "");
    setMissing(false);
    void api.workspaceRecent().then((res) => setRecent(res.recent)).catch(() => setRecent([]));
    void api.workspaceBrowse(workspace?.path).then(setBrowse).catch(() => setBrowse(null));
  }, [open, workspace?.path]);

  if (!open) return null;

  const submit = async (create: boolean): Promise<void> => {
    const next = path.trim();
    if (next === "") return;
    setBusy(true);
    try {
      const outcome = await switchWorkspace(next, create);
      setMissing(outcome === "missing");
    } finally {
      setBusy(false);
    }
  };

  const openFolder = (dir: string): void => {
    setPath(dir);
    setMissing(false);
    void api.workspaceBrowse(dir).then(setBrowse).catch(() => undefined);
  };

  const others = recent.filter((dir) => dir !== workspace?.path);

  return (
    <div
      className="fixed inset-0 z-40 flex items-start justify-center bg-[var(--hs-overlay)] pt-[12vh]"
      onMouseDown={(event) => {
        if (event.target === event.currentTarget) setOpen(false);
      }}
      data-testid="workspace-dialog"
      role="dialog"
      aria-modal="true"
      aria-label="Choose a folder to work in"
    >
      <div className="w-[520px] max-w-[calc(100vw-32px)] overflow-hidden rounded-md border border-line-strong bg-surface shadow-2xl">
        <div className="flex items-center gap-1.5 border-b border-line px-2 py-1.5">
          <Icon name="folder" size={13} />
          <span className="text-[12px] font-medium">Choose a folder to work in</span>
          <button
            type="button"
            onClick={() => setOpen(false)}
            className="ml-auto text-faint hover:text-fg"
            aria-label="Close"
          >
            <Icon name="x" size={13} />
          </button>
        </div>
        <div className="p-2">
          <label className="mb-1 block font-mono text-[10px] uppercase tracking-wider text-faint" htmlFor="workspace-path">
            folder
          </label>
          <input
            id="workspace-path"
            autoFocus
            value={path}
            onChange={(event) => {
              setPath(event.target.value);
              setMissing(false);
            }}
            onKeyDown={(event) => {
              if (event.key === "Enter") void submit(missing);
              if (event.key === "Escape") setOpen(false);
            }}
            className="h-7 w-full rounded-sm border border-line bg-surface-2 px-1.5 font-mono text-[12px] text-fg outline-none focus:border-accent"
            data-testid="workspace-path-input"
            spellCheck={false}
          />
          {missing && (
            <div className="mt-1.5 text-[11px] text-warn" data-testid="workspace-missing">
              This folder doesn&apos;t exist yet. Create it and work there?
            </div>
          )}

          {others.length > 0 && (
            <div className="mt-2" data-testid="workspace-recent">
              <div className="mb-0.5 font-mono text-[10px] uppercase tracking-wider text-faint">recent</div>
              {others.slice(0, 5).map((dir) => (
                <button key={dir} type="button" className={LIST_ROW} onClick={() => openFolder(dir)}>
                  <Icon name="folder" size={11} />
                  <span className="min-w-0 truncate">{dir}</span>
                </button>
              ))}
            </div>
          )}

          {browse !== null && (
            <div className="mt-2" data-testid="workspace-browse">
              <div className="mb-0.5 truncate font-mono text-[10px] uppercase tracking-wider text-faint">inside {browse.path}</div>
              <div className="hs-scroll max-h-40 overflow-y-auto">
                {browse.parent !== null && (
                  <button type="button" className={LIST_ROW} onClick={() => openFolder(browse.parent as string)}>
                    <span className="w-[11px] text-center">{"↑"}</span>
                    <span>up one level</span>
                  </button>
                )}
                {browse.dirs.map((dir) => (
                  <button key={dir} type="button" className={LIST_ROW} onClick={() => openFolder(browse.path.replace(/[\\/]+$/, "") + "\\" + dir)}>
                    <Icon name="folder" size={11} />
                    <span className="min-w-0 truncate">{dir}</span>
                  </button>
                ))}
                {browse.dirs.length === 0 && <div className="px-1 py-0.5 text-[11px] text-faint">No folders here.</div>}
              </div>
            </div>
          )}

          <p className="mt-1.5 text-[11px] text-faint">
            The agent works in this folder and it stays selected next time. You can&apos;t change it while the agent is
            running.
          </p>
        </div>
        <div className="flex items-center justify-end gap-1.5 border-t border-line px-2 py-1.5">
          <button
            type="button"
            onClick={() => setOpen(false)}
            className="h-6 rounded-sm border border-line bg-surface-2 px-2 text-[11px] text-muted hover:text-fg"
          >
            Cancel
          </button>
          <button
            type="button"
            onClick={() => void submit(missing)}
            disabled={busy || path.trim() === ""}
            className="h-6 rounded-sm border border-accent/50 bg-accent px-2 text-[11px] font-medium text-accent-fg disabled:opacity-50"
            data-testid="workspace-submit"
          >
            {busy ? "Switching…" : missing ? "Create folder" : "Work here"}
          </button>
        </div>
      </div>
    </div>
  );
}
