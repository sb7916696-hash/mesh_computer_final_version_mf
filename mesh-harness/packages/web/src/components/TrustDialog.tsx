/**
 * Asks before a folder's own settings take effect, and shows exactly what they
 * would do. "Keep restricted" is the default choice: Esc and Enter both pick it.
 */
import { useEffect, useRef } from "react";
import { useApp } from "../store/app";
import { Icon } from "./icons";

function Section({ title, rows }: { title: string; rows: string[] }) {
  if (rows.length === 0) return null;
  return (
    <div className="flex flex-col gap-0.5">
      <div className="text-[11px] font-medium text-muted">{title}</div>
      {rows.map((row, index) => (
        <div key={index} className="break-all rounded-sm bg-surface-2 px-1.5 py-0.5 font-mono text-[11px] text-fg">
          {row}
        </div>
      ))}
    </div>
  );
}

export function TrustDialog() {
  const open = useApp((s) => s.trustDialogOpen);
  const trust = useApp((s) => s.trust);
  const grantTrust = useApp((s) => s.grantTrust);
  const dismissTrust = useApp((s) => s.dismissTrust);
  const keepRestricted = useRef<HTMLButtonElement | null>(null);

  useEffect(() => {
    if (!open) return;
    keepRestricted.current?.focus();
    const onKey = (event: KeyboardEvent): void => {
      if (event.key === "Escape") dismissTrust();
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [open, dismissTrust]);

  if (!open || trust === null) return null;

  const changed = trust.state === "changed";
  return (
    <div
      className="fixed inset-0 z-50 flex items-center justify-center bg-[var(--hs-overlay)] p-4"
      data-testid="trust-dialog"
      role="alertdialog"
      aria-modal="true"
      aria-labelledby="trust-title"
    >
      <div className="flex max-h-[85vh] w-[560px] max-w-full flex-col overflow-hidden rounded-md border border-warn/50 bg-surface shadow-2xl">
        <div className="flex items-center gap-2 border-b border-line px-3 py-2">
          <span className="text-warn"><Icon name="shield" size={15} /></span>
          <h2 id="trust-title" className="text-[13px] font-medium text-fg">
            {changed ? "This folder's settings changed" : "Do you trust this folder?"}
          </h2>
        </div>

        <div className="hs-scroll flex min-h-0 flex-1 flex-col gap-2.5 overflow-y-auto p-3">
          <div className="break-all font-mono text-[11px] text-muted" data-testid="trust-path">{trust.path}</div>
          <p className="text-[12px] leading-5 text-muted">
            {changed
              ? "They are off until you review them again. Check what changed before trusting them."
              : "Its settings can run commands on your computer and change what the agent may do without asking. They stay off unless you trust this folder."}
          </p>

          <Section
            title="Commands that would run automatically (hooks)"
            rows={trust.hooks.map((h) => h.event + (h.matcher !== null ? " [" + h.matcher + "]" : "") + ": " + h.command)}
          />
          <Section
            title="MCP servers that would start"
            rows={trust.mcpServers.map(
              (s) => s.name + ": " + s.target + (s.envNames.length > 0 ? "  (env: " + s.envNames.join(", ") + ")" : ""),
            )}
          />
          <Section
            title="Model providers it would add (keys you enter for them go to these addresses)"
            rows={trust.customProviders.map((p) => p.displayName + ": " + p.baseUrl)}
          />
          <Section
            title="Language servers that would start"
            rows={trust.lspServers.map(
              (s) => s.name + ": " + s.command + (s.extensions.length > 0 ? "  (" + s.extensions.join(" ") + ")" : ""),
            )}
          />
          <Section
            title="Tools that would run without asking"
            rows={trust.allowRules}
          />
          <Section
            title="Permission mode for new sessions"
            rows={trust.permissionMode !== null ? [trust.permissionMode] : []}
          />
          <Section
            title="Tools it would block"
            rows={trust.denyRules}
          />
        </div>

        <div className="flex items-center justify-end gap-1.5 border-t border-line px-3 py-2">
          <button
            ref={keepRestricted}
            type="button"
            onClick={dismissTrust}
            className="h-7 rounded-sm border border-line-strong bg-surface-2 px-3 text-[12px] text-fg hover:bg-surface-3"
            data-testid="trust-decline"
          >
            Keep restricted
          </button>
          <button
            type="button"
            onClick={() => void grantTrust()}
            className="h-7 rounded-sm border border-warn/50 px-3 text-[12px] text-warn hover:bg-warn/10"
            data-testid="trust-accept"
          >
            Trust this folder
          </button>
        </div>
      </div>
    </div>
  );
}
