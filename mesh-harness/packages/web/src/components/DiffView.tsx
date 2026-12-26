/** Unified diff rows (spec 16 §Tool card UX) for Edit / MultiEdit / Write. */
import type { DiffResult } from "../lib/diff";

export function DiffView({ diff, testId = "diff-view" }: { diff: DiffResult; testId?: string }) {
  return (
    <div className="hs-code overflow-x-auto border-t border-line" data-testid={testId}>
      <table className="w-full border-collapse">
        <tbody>
          {diff.rows.map((row, index) => {
            if (row.type === "hunk") {
              return (
                <tr key={index} className="bg-surface-2/60 text-faint">
                  <td colSpan={3} className="select-none px-2 py-0.5 text-[11px]">
                    {row.text}
                  </td>
                </tr>
              );
            }
            const add = row.type === "add";
            const del = row.type === "del";
            return (
              <tr
                key={index}
                data-testid={add ? "diff-row-add" : del ? "diff-row-del" : "diff-row-ctx"}
                className={add ? "bg-add-bg text-add-fg" : del ? "bg-del-bg text-del-fg" : "text-muted"}
              >
                <td className="w-9 select-none border-r border-line/60 px-1 text-right text-[10px] text-faint">
                  {row.oldNo ?? ""}
                </td>
                <td className="w-9 select-none border-r border-line/60 px-1 text-right text-[10px] text-faint">
                  {row.newNo ?? ""}
                </td>
                <td className="whitespace-pre-wrap break-words px-2 py-0">
                  <span className="select-none pr-1 opacity-60">{add ? "+" : del ? "-" : " "}</span>
                  {row.text === "" ? "\u00a0" : row.text}
                </td>
              </tr>
            );
          })}
        </tbody>
      </table>
    </div>
  );
}
