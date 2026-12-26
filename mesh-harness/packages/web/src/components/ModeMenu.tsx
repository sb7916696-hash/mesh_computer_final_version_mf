/**
 * Permission mode menu, laid out like Claude Code's: what each mode does, a check on the one
 * in use, number keys, and Bypass behind an Enable button with a confirmation.
 */
import { useEffect, useRef, useState } from "react";
import { Icon } from "./icons";

export type Mode = "default" | "auto" | "acceptEdits" | "plan" | "bypass";

const ITEMS: Array<{ key: Exclude<Mode, "bypass">; label: string; hint: string }> = [
  { key: "auto", label: "Auto", hint: "THE-VEL handles permission decisions; asks only before destructive commands" },
  { key: "default", label: "Manual", hint: "Always ask before making changes" },
  { key: "acceptEdits", label: "Accept edits", hint: "Automatically accept all file edits" },
  { key: "plan", label: "Plan", hint: "Create a plan before making changes" },
];

export const MODE_LABEL: Record<Mode, string> = { auto: "Auto", default: "Manual", acceptEdits: "Accept edits", plan: "Plan", bypass: "Bypass" };

export function ModeMenu({ mode, onChange }: { mode: Mode; onChange: (mode: Mode) => void }) {
  const [open, setOpen] = useState(false);
  const box = useRef<HTMLDivElement | null>(null);

  const pick = (next: Mode): void => {
    setOpen(false);
    if (next === mode) return;
    if (next === "bypass") {
      const ok = typeof window.confirm === "function" && window.confirm("Bypass permissions runs every tool call without asking, including commands that change or delete files. Turn it on?");
      if (!ok) return;
    }
    onChange(next);
  };

  useEffect(() => {
    if (!open) return;
    const onDown = (event: MouseEvent): void => {
      if (box.current !== null && !box.current.contains(event.target as Node)) setOpen(false);
    };
    const onKey = (event: KeyboardEvent): void => {
      if (event.key === "Escape") setOpen(false);
      const n = Number(event.key);
      if (n >= 1 && n <= ITEMS.length) {
        event.preventDefault();
        pick(ITEMS[n - 1]!.key);
      }
    };
    window.addEventListener("mousedown", onDown);
    window.addEventListener("keydown", onKey);
    return () => {
      window.removeEventListener("mousedown", onDown);
      window.removeEventListener("keydown", onKey);
    };
  });

  return (
    <div className="relative" ref={box}>
      <button
        type="button"
        onClick={() => setOpen(!open)}
        aria-expanded={open}
        aria-haspopup="menu"
        className={
          "inline-flex h-6 items-center gap-1 rounded-sm border bg-surface-2 px-1.5 font-mono text-[11px] " +
          (mode === "bypass" ? "border-danger/50 text-danger" : mode === "plan" ? "border-accent/40 text-accent" : "border-line text-muted hover:text-fg")
        }
        title="Permission mode"
        data-testid="mode-pill"
        data-mode={mode}
      >
        <Icon name={mode === "bypass" ? "alert" : "shield"} size={11} />
        {MODE_LABEL[mode]}
      </button>
      {open && (
        <div role="menu" className="absolute bottom-8 left-0 z-40 w-80 rounded-md border border-line bg-surface p-1 shadow-lg" data-testid="mode-menu">
          <div className="px-2 pb-1 pt-0.5 text-[11px] text-faint">Mode</div>
          {ITEMS.map((item, i) => (
            <button
              key={item.key}
              type="button"
              role="menuitemradio"
              aria-checked={mode === item.key}
              onClick={() => pick(item.key)}
              className="flex w-full items-start gap-2 rounded-sm px-2 py-1 text-left hover:bg-surface-2"
              data-testid={"mode-option-" + item.key}
            >
              <span className="min-w-0 flex-1">
                <span className="block text-[13px] text-fg">{item.label}</span>
                <span className="block text-[11px] text-muted">{item.hint}</span>
              </span>
              <span className="w-4 pt-0.5 text-accent">{mode === item.key ? "✓" : ""}</span>
              <span className="w-3 pt-0.5 text-right font-mono text-[11px] text-faint">{i + 1}</span>
            </button>
          ))}
          <div className="mt-1 flex items-center gap-2 border-t border-line px-2 pt-1.5">
            <span className="flex-1 text-[13px] text-fg">Bypass permissions</span>
            <button
              type="button"
              onClick={() => pick(mode === "bypass" ? "default" : "bypass")}
              className={"rounded-sm px-2 py-0.5 text-[12px] " + (mode === "bypass" ? "text-danger hover:bg-surface-2" : "text-fg hover:bg-surface-2")}
              data-testid="mode-option-bypass"
            >
              {mode === "bypass" ? "Turn off" : "Enable"}
            </button>
          </div>
        </div>
      )}
    </div>
  );
}
