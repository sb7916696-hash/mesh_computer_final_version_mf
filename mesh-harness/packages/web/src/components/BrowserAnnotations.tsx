/**
 * Drawing tools over the Browser panel's page: pencil, rectangle and text. Marks are kept in
 * the page's own pixels, so they line up with the screenshot whatever size the panel is, and
 * `renderAnnotated` bakes them into a PNG the composer attaches for the model to see.
 */
import { useRef, useState, type PointerEvent as ReactPointerEvent } from "react";

export type DrawTool = "pencil" | "rect" | "text";

export type Mark =
  | { kind: "pencil"; points: Array<[number, number]> }
  | { kind: "rect"; x: number; y: number; w: number; h: number }
  | { kind: "text"; x: number; y: number; text: string };

/** One colour that reads on light and dark pages alike, as markup tools use. */
const INK = "#ef4444";
const STROKE = 3;
const FONT = 18;

function pathOf(points: Array<[number, number]>): string {
  return points.map(([x, y], i) => (i === 0 ? "M" : "L") + x + " " + y).join(" ");
}

function boxOf(a: [number, number], b: [number, number]): { x: number; y: number; w: number; h: number } {
  return { x: Math.min(a[0], b[0]), y: Math.min(a[1], b[1]), w: Math.abs(a[0] - b[0]), h: Math.abs(a[1] - b[1]) };
}

export function AnnotationLayer({
  width,
  height,
  tool,
  marks,
  onAdd,
}: {
  width: number;
  height: number;
  tool: DrawTool;
  marks: Mark[];
  onAdd: (mark: Mark) => void;
}) {
  const svg = useRef<SVGSVGElement | null>(null);
  const [draft, setDraft] = useState<Mark | null>(null);
  const start = useRef<[number, number] | null>(null);
  const [typing, setTyping] = useState<{ x: number; y: number; text: string } | null>(null);

  const toPage = (event: ReactPointerEvent): [number, number] => {
    const box = svg.current?.getBoundingClientRect();
    if (box === undefined || box.width === 0 || box.height === 0) return [0, 0];
    return [
      Math.round(((event.clientX - box.left) / box.width) * width),
      Math.round(((event.clientY - box.top) / box.height) * height),
    ];
  };

  const commitText = (): void => {
    if (typing !== null && typing.text.trim() !== "") onAdd({ kind: "text", x: typing.x, y: typing.y, text: typing.text.trim() });
    setTyping(null);
  };

  const down = (event: ReactPointerEvent<SVGSVGElement>): void => {
    event.preventDefault();
    event.stopPropagation();
    const point = toPage(event);
    if (tool === "text") {
      commitText();
      setTyping({ x: point[0], y: point[1], text: "" });
      return;
    }
    event.currentTarget.setPointerCapture(event.pointerId);
    start.current = point;
    setDraft(tool === "pencil" ? { kind: "pencil", points: [point] } : { kind: "rect", x: point[0], y: point[1], w: 0, h: 0 });
  };

  const move = (event: ReactPointerEvent<SVGSVGElement>): void => {
    if (start.current === null || draft === null) return;
    const point = toPage(event);
    if (draft.kind === "pencil") setDraft({ kind: "pencil", points: [...draft.points, point] });
    else setDraft({ kind: "rect", ...boxOf(start.current, point) });
  };

  const up = (): void => {
    if (draft !== null) {
      const big = draft.kind === "pencil" ? draft.points.length > 1 : draft.kind === "rect" ? draft.w > 3 && draft.h > 3 : true;
      if (big) onAdd(draft);
    }
    start.current = null;
    setDraft(null);
  };

  const shown = draft === null ? marks : [...marks, draft];
  return (
    <>
      <svg
        ref={svg}
        viewBox={`0 0 ${width} ${height}`}
        preserveAspectRatio="none"
        className={"absolute inset-0 h-full w-full touch-none " + (tool === "text" ? "cursor-text" : "cursor-crosshair")}
        onPointerDown={down}
        onPointerMove={move}
        onPointerUp={up}
        onPointerCancel={up}
        onClick={(event) => event.stopPropagation()}
        data-testid="browser-annotations"
      >
        {shown.map((mark, i) =>
          mark.kind === "pencil" ? (
            <path key={i} d={pathOf(mark.points)} fill="none" stroke={INK} strokeWidth={STROKE} strokeLinecap="round" strokeLinejoin="round" />
          ) : mark.kind === "rect" ? (
            <rect key={i} x={mark.x} y={mark.y} width={mark.w} height={mark.h} fill="none" stroke={INK} strokeWidth={STROKE} rx={2} />
          ) : (
            <text key={i} x={mark.x} y={mark.y} fill={INK} fontSize={FONT} fontWeight={600} dominantBaseline="hanging" fontFamily="system-ui, sans-serif">
              {mark.text}
            </text>
          ),
        )}
      </svg>
      {typing !== null && (
        <input
          autoFocus
          value={typing.text}
          onChange={(event) => setTyping({ ...typing, text: event.target.value })}
          onKeyDown={(event) => {
            event.stopPropagation();
            if (event.key === "Enter") commitText();
            if (event.key === "Escape") setTyping(null);
          }}
          onBlur={commitText}
          placeholder="Type a note"
          className="absolute z-30 w-40 rounded-sm border border-danger/60 bg-surface px-1 py-0.5 text-[11px] text-fg outline-none"
          style={{ left: `${(typing.x / width) * 100}%`, top: `${(typing.y / height) * 100}%` }}
          data-testid="browser-annotation-text"
        />
      )}
    </>
  );
}

/** The screenshot with the marks drawn on it, as a PNG file. */
export async function renderAnnotated(image: HTMLImageElement, marks: Mark[], width: number, height: number): Promise<File> {
  const canvas = document.createElement("canvas");
  canvas.width = width;
  canvas.height = height;
  const g = canvas.getContext("2d");
  if (g === null) throw new Error("This browser cannot draw the annotated screenshot");
  g.drawImage(image, 0, 0, width, height);
  g.strokeStyle = INK;
  g.fillStyle = INK;
  g.lineWidth = STROKE;
  g.lineCap = "round";
  g.lineJoin = "round";
  g.font = `600 ${FONT}px system-ui, sans-serif`;
  g.textBaseline = "top";
  for (const mark of marks) {
    if (mark.kind === "pencil") {
      g.beginPath();
      mark.points.forEach(([x, y], i) => (i === 0 ? g.moveTo(x, y) : g.lineTo(x, y)));
      g.stroke();
    } else if (mark.kind === "rect") {
      g.strokeRect(mark.x, mark.y, mark.w, mark.h);
    } else {
      g.fillText(mark.text, mark.x, mark.y);
    }
  }
  const blob = await new Promise<Blob | null>((resolve) => canvas.toBlob(resolve, "image/png"));
  if (blob === null) throw new Error("Could not make the annotated screenshot");
  return new File([blob], "browser-annotation-" + Date.now() + ".png", { type: "image/png" });
}
