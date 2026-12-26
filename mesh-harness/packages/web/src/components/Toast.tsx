/** Transient toast (single slot, store-managed timeout). */
import { useApp } from "../store/app";
import { Icon } from "./icons";

export function Toast() {
  const toast = useApp((s) => s.toast);
  const dismiss = useApp((s) => s.dismissToast);
  if (toast === null) return null;

  const tone =
    toast.tone === "error"
      ? "border-danger/50 text-danger"
      : toast.tone === "warn"
        ? "border-warn/50 text-warn"
        : "border-line text-muted";

  return (
    <div
      className="pointer-events-auto fixed bottom-4 left-1/2 z-50 -translate-x-1/2"
      role="status"
      data-testid="toast"
    >
      <div
        className={"flex items-center gap-2 rounded-md border bg-surface px-2.5 py-1.5 text-[12px] shadow-lg " + tone}
      >
        <Icon name={toast.tone === "info" ? "check" : "alert"} size={12} />
        <span className="max-w-[420px] truncate">{toast.text}</span>
        <button type="button" onClick={dismiss} className="text-faint hover:text-fg" aria-label="Dismiss">
          <Icon name="x" size={11} />
        </button>
      </div>
    </div>
  );
}
