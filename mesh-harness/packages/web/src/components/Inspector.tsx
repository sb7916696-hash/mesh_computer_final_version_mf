/**
 * Right inspector (master §11.1): live Todo list + modified files/checkpoints.
 */
import { useMemo, useState } from "react";
import { displayPath, formatClock } from "../lib/format";
import { isDiffTool } from "../lib/diff";
import { asRecord } from "../lib/tool-meta";
import { useApp } from "../store/app";
import { useSession, type TodoView } from "../store/session";
import { Icon } from "./icons";
import { Badge, EmptyState } from "./primitives";

type Tab = "todos" | "files";

export function Inspector() {
  const todos = useSession((s) => s.todos);
  const parts = useSession((s) => s.parts);
  const detail = useSession((s) => s.detail);
  const revert = useSession((s) => s.revert);
  const workspace = useApp((s) => s.workspace);
  const [tab, setTab] = useState<Tab>("todos");

  const files = useMemo(() => {
    const map = new Map<string, number>();
    for (const part of parts) {
      if (part.kind !== "tool" || !isDiffTool(part.name) || part.state === "denied") continue;
      const record = asRecord(part.input);
      const path = typeof record.file_path === "string" ? record.file_path : "";
      if (path === "") continue;
      map.set(path, (map.get(path) ?? 0) + 1);
    }
    return [...map.entries()].map(([path, edits]) => ({ path, edits }));
  }, [parts]);

  const done = todos.filter((t) => t.status === "completed").length;

  return (
    <aside
      className="flex h-full w-[280px] shrink-0 flex-col border-l border-line bg-surface"
      data-testid="inspector"
    >
      <div className="flex h-9 shrink-0 items-center gap-1 border-b border-line px-1.5">
        <TabButton active={tab === "todos"} onClick={() => setTab("todos")} label="Todos" count={todos.length} />
        <TabButton active={tab === "files"} onClick={() => setTab("files")} label="Files" count={files.length} />
      </div>

      {tab === "todos" ? (
        <div className="hs-scroll min-h-0 flex-1 overflow-y-auto p-1.5" data-testid="todo-panel">
          {todos.length === 0 ? (
            <div className="py-6">
              <EmptyState text="No todos yet" hint="The agent's TodoWrite plan appears here live." />
            </div>
          ) : (
            <>
              <div className="mb-1.5 flex items-center gap-2 px-1">
                <span className="font-mono text-[10px] text-faint">
                  {done}/{todos.length} complete
                </span>
                <span className="relative h-1 flex-1 overflow-hidden rounded-full bg-surface-3">
                  <span
                    className="absolute inset-y-0 left-0 rounded-full bg-ok"
                    style={{ width: Math.round((done / Math.max(1, todos.length)) * 100) + "%" }}
                  />
                </span>
              </div>
              <ul className="flex flex-col gap-0.5">
                {todos.map((todo) => (
                  <TodoRow key={todo.id} todo={todo} />
                ))}
              </ul>
            </>
          )}
        </div>
      ) : (
        <div className="hs-scroll min-h-0 flex-1 overflow-y-auto p-1.5" data-testid="files-panel">
          <h3 className="px-1 pb-1 font-mono text-[10px] uppercase tracking-wider text-faint">
            modified in session
          </h3>
          {files.length === 0 ? (
            <div className="px-1 py-2 text-[11px] text-faint">No file edits yet.</div>
          ) : (
            <ul className="flex flex-col gap-0.5">
              {files.map((file) => (
                <li
                  key={file.path}
                  className="flex items-center gap-1.5 rounded-sm px-1 py-0.5 font-mono text-[11px] text-muted"
                  title={file.path}
                >
                  <Icon name="file" size={11} />
                  <span className="truncate">{displayPath(file.path, workspace?.path ?? null)}</span>
                  <span className="ml-auto text-[10px] text-faint">{file.edits}×</span>
                </li>
              ))}
            </ul>
          )}

          <h3 className="px-1 pb-1 pt-3 font-mono text-[10px] uppercase tracking-wider text-faint">
            checkpoints
          </h3>
          {(detail?.checkpoints.length ?? 0) === 0 ? (
            <div className="px-1 py-2 text-[11px] text-faint">No checkpoints captured yet.</div>
          ) : (
            <ul className="flex flex-col gap-0.5">
              {[...(detail?.checkpoints ?? [])].reverse().map((checkpoint) => (
                <li
                  key={checkpoint.ckptId}
                  className="flex items-center gap-1.5 rounded-sm px-1 py-0.5 font-mono text-[11px] text-muted hover:bg-surface-2"
                >
                  <Icon name="clock" size={11} />
                  <span>{formatClock(checkpoint.createdAt)}</span>
                  <Badge>{checkpoint.files} files</Badge>
                  <button
                    type="button"
                    onClick={() => void revert(checkpoint.ckptId)}
                    className="ml-auto rounded-sm px-1 text-[10px] text-muted hover:text-warn"
                    data-testid="checkpoint-revert"
                  >
                    revert
                  </button>
                </li>
              ))}
            </ul>
          )}
        </div>
      )}
    </aside>
  );
}

function TabButton({
  active,
  label,
  count,
  onClick,
}: {
  active: boolean;
  label: string;
  count: number;
  onClick: () => void;
}) {
  return (
    <button
      type="button"
      onClick={onClick}
      data-testid={"inspector-tab-" + label.toLowerCase()}
      className={
        "inline-flex h-6 items-center gap-1 rounded-sm px-1.5 font-mono text-[11px] " +
        (active ? "bg-surface-3 text-fg" : "text-muted hover:bg-surface-2 hover:text-fg")
      }
    >
      {label}
      <span className="text-[10px] text-faint">{count}</span>
    </button>
  );
}

function TodoRow({ todo }: { todo: TodoView }) {
  const glyph =
    todo.status === "completed" ? "check" : todo.status === "in_progress" ? "play" : null;
  return (
    <li
      className="flex items-start gap-1.5 rounded-sm px-1 py-0.5"
      data-testid="todo-item"
      data-status={todo.status}
    >
      <span
        className={
          "mt-0.5 flex h-3.5 w-3.5 shrink-0 items-center justify-center border " +
          (todo.status === "completed"
            ? "border-ok/50 text-ok"
            : todo.status === "in_progress"
              ? "border-accent/50 text-accent hs-pulse"
              : "border-line-strong text-transparent")
        }
      >
        {glyph === null ? (
          <span className="h-1 w-1" />
        ) : (
          <Icon name={glyph} size={9} strokeWidth={2} />
        )}
      </span>
      <span
        className={
          "text-[12px] leading-4 " +
          (todo.status === "completed"
            ? "text-faint line-through"
            : todo.status === "in_progress"
              ? "text-fg"
              : "text-muted")
        }
      >
        {todo.content}
      </span>
      {todo.priority === "high" && <Badge tone="warn" className="ml-auto">high</Badge>}
    </li>
  );
}
