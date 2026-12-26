/**
 * Minimal, dependency-free Markdown renderer for plan approval cards and
 * command output. Supports headings, fenced code, lists, blockquotes, inline
 * code and bold — everything the ExitPlanMode prompt produces, nothing more.
 * Never uses innerHTML (spec 16 §Edge cases: no half-rendered/injected HTML).
 */
import type { ReactNode } from "react";

function inline(text: string, keyPrefix: string): ReactNode[] {
  const out: ReactNode[] = [];
  let index = 0;
  let key = 0;

  while (index < text.length) {
    const tick = text.indexOf("`", index);
    const bold = text.indexOf("**", index);
    const next = tick < 0 ? bold : bold < 0 ? tick : Math.min(tick, bold);

    if (next < 0) {
      out.push(text.slice(index));
      break;
    }
    if (next > index) out.push(text.slice(index, next));

    if (next === tick) {
      const end = text.indexOf("`", tick + 1);
      if (end < 0) {
        out.push(text.slice(tick));
        break;
      }
      out.push(
        <code
          key={keyPrefix + "-c" + key++}
          className="rounded-sm border border-line bg-code-bg px-1 font-mono text-[11px] text-fg"
        >
          {text.slice(tick + 1, end)}
        </code>,
      );
      index = end + 1;
    } else {
      const end = text.indexOf("**", bold + 2);
      if (end < 0) {
        out.push(text.slice(bold));
        break;
      }
      out.push(
        <strong key={keyPrefix + "-b" + key++} className="font-semibold text-fg">
          {text.slice(bold + 2, end)}
        </strong>,
      );
      index = end + 2;
    }
  }
  return out;
}

export function Markdown({ text, testId }: { text: string; testId?: string }) {
  const lines = text.replace(/\r\n/g, "\n").split("\n");
  const blocks: ReactNode[] = [];
  let index = 0;
  let key = 0;

  while (index < lines.length) {
    const line = lines[index] ?? "";

    if (line.trim() === "") {
      index += 1;
      continue;
    }

    if (line.startsWith("```")) {
      const body: string[] = [];
      index += 1;
      while (index < lines.length && !(lines[index] ?? "").startsWith("```")) {
        body.push(lines[index] ?? "");
        index += 1;
      }
      index += 1;
      blocks.push(
        <pre
          key={"pre" + key++}
          className="hs-code hs-pre my-1 max-h-72 overflow-auto rounded-sm border border-line bg-code-bg p-1.5 text-[11px] text-fg/90"
        >
          {body.join("\n")}
        </pre>,
      );
      continue;
    }

    const heading = /^(#{1,4})\s+(.*)$/.exec(line);
    if (heading !== null) {
      const level = heading[1]?.length ?? 1;
      const content = heading[2] ?? "";
      const size = level === 1 ? "text-[14px]" : level === 2 ? "text-[13px]" : "text-[12px]";
      blocks.push(
        <div key={"h" + key++} className={"mt-1.5 mb-0.5 font-semibold text-fg " + size}>
          {inline(content, "h" + key)}
        </div>,
      );
      index += 1;
      continue;
    }

    if (/^\s*([-*]|\d+\.)\s+/.test(line)) {
      const items: string[] = [];
      while (index < lines.length && /^\s*([-*]|\d+\.)\s+/.test(lines[index] ?? "")) {
        items.push((lines[index] ?? "").replace(/^\s*([-*]|\d+\.)\s+/, ""));
        index += 1;
      }
      blocks.push(
        <ul key={"ul" + key++} className="my-0.5 flex list-disc flex-col gap-0.5 pl-4 text-[12px]">
          {items.map((item, itemIndex) => (
            <li key={itemIndex}>{inline(item, "li" + key + "-" + itemIndex)}</li>
          ))}
        </ul>,
      );
      continue;
    }

    if (line.startsWith(">")) {
      blocks.push(
        <blockquote
          key={"q" + key++}
          className="my-1 border-l-2 border-line-strong pl-2 text-[12px] text-muted"
        >
          {inline(line.replace(/^>\s?/, ""), "q" + key)}
        </blockquote>,
      );
      index += 1;
      continue;
    }

    const paragraph: string[] = [];
    while (
      index < lines.length &&
      (lines[index] ?? "").trim() !== "" &&
      !(lines[index] ?? "").startsWith("```") &&
      !/^(#{1,4})\s+/.test(lines[index] ?? "") &&
      !/^\s*([-*]|\d+\.)\s+/.test(lines[index] ?? "") &&
      !(lines[index] ?? "").startsWith(">")
    ) {
      paragraph.push(lines[index] ?? "");
      index += 1;
    }
    blocks.push(
      <p key={"p" + key++} className="my-0.5 whitespace-pre-wrap text-[12px] leading-5">
        {inline(paragraph.join("\n"), "p" + key)}
      </p>,
    );
  }

  return (
    <div className="text-muted" data-testid={testId}>
      {blocks}
    </div>
  );
}
