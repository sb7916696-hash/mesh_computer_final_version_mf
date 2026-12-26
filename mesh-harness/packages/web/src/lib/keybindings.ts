/**
 * Keyboard shortcuts: defaults, plus the user's own from `keybindings` in user settings.
 */
export type ShortcutAction = "newSession" | "toggleRail" | "toggleInspector" | "modelPicker" | "settings" | "terminal" | "backgroundCommand" | "sendNow";

export const SHORTCUT_LABELS: Record<ShortcutAction, string> = {
  newSession: "New session",
  toggleRail: "Show or hide sessions",
  toggleInspector: "Show or hide inspector",
  modelPicker: "Choose a model",
  settings: "Open settings",
  terminal: "Show or hide terminal",
  backgroundCommand: "Move a running command to the background",
  sendNow: "Send queued messages now",
};

/** `backgroundCommand` shares Ctrl+B with `toggleRail` on purpose: see actionFor. */
export const DEFAULT_SHORTCUTS: Record<ShortcutAction, string> = {
  newSession: "ctrl+n",
  toggleRail: "ctrl+b",
  toggleInspector: "ctrl+i",
  modelPicker: "ctrl+m",
  settings: "ctrl+,",
  terminal: "ctrl+`",
  backgroundCommand: "ctrl+b",
  sendNow: "ctrl+enter",
};

let active: Record<ShortcutAction, string> = { ...DEFAULT_SHORTCUTS };

/** Applies saved shortcuts; anything missing or not text keeps its default. */
export function setShortcuts(saved: unknown): void {
  const next = { ...DEFAULT_SHORTCUTS };
  if (typeof saved === "object" && saved !== null) {
    for (const action of Object.keys(DEFAULT_SHORTCUTS) as ShortcutAction[]) {
      const combo = (saved as Record<string, unknown>)[action];
      if (typeof combo === "string" && combo.trim() !== "") next[action] = combo.trim().toLowerCase();
    }
  }
  active = next;
}

export function currentShortcuts(): Record<ShortcutAction, string> {
  return active;
}

/** "ctrl+shift+k" from a key press, or null for a modifier on its own. */
export function comboFromEvent(event: Pick<KeyboardEvent, "key" | "ctrlKey" | "metaKey" | "altKey" | "shiftKey">): string | null {
  const key = event.key.toLowerCase();
  if (["control", "meta", "alt", "shift"].includes(key)) return null;
  return [event.ctrlKey || event.metaKey ? "ctrl" : "", event.altKey ? "alt" : "", event.shiftKey ? "shift" : "", key].filter((p) => p !== "").join("+");
}

/**
 * Which action a key press means. A shortcut needs Ctrl or Alt, so typing is never taken over.
 * Ctrl+B moves a running command to the background, as in Claude Code, and keeps its older
 * job of showing or hiding the sessions the rest of the time.
 */
export function actionFor(
  event: Pick<KeyboardEvent, "key" | "ctrlKey" | "metaKey" | "altKey" | "shiftKey">,
  commandRunning = false,
): ShortcutAction | null {
  if (!event.ctrlKey && !event.metaKey && !event.altKey) return null;
  const combo = comboFromEvent(event);
  if (combo === null) return null;
  const matches = (Object.keys(active) as ShortcutAction[]).filter((action) => active[action] === combo);
  if (commandRunning && matches.includes("backgroundCommand")) return "backgroundCommand";
  return matches.find((action) => action !== "backgroundCommand") ?? matches[0] ?? null;
}
