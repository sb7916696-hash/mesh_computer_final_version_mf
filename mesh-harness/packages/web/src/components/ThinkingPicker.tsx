/**
 * The prompt bar's thinking level: Default lets each model's own setting decide (Auto picks
 * from the task and the project), or force Low, Medium or High for every model.
 */
import { useEffect, useState } from "react";
import { api } from "../lib/api";
import { errorText, useApp } from "../store/app";

const LEVELS = ["default", "low", "medium", "high"] as const;
type Level = (typeof LEVELS)[number];
const LABEL: Record<Level, string> = { default: "Thinking: Default", low: "Thinking: Low", medium: "Thinking: Medium", high: "Thinking: High" };

export function ThinkingPicker() {
  const toastNow = useApp((s) => s.toastNow);
  const [level, setLevel] = useState<Level>("default");
  useEffect(() => {
    void api.router().then((view) => setLevel(view.thinking)).catch(() => undefined);
  }, []);
  return (
    <select
      className="h-6 rounded-sm border border-line bg-surface-2 px-1 font-mono text-[11px] text-muted hover:text-fg"
      value={level}
      onChange={(e) => {
        const next = e.target.value as Level;
        setLevel(next);
        void api.saveRouter({ thinking: next }).catch((error: unknown) => toastNow(errorText(error), "error"));
      }}
      title="How hard models think. Default: each model's own setting, which on Auto picks from the task and the project's stack."
      aria-label="Thinking level"
      data-testid="thinking-picker"
    >
      {LEVELS.map((l) => <option key={l} value={l}>{LABEL[l]}</option>)}
    </select>
  );
}
