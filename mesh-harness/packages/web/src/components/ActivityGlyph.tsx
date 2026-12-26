/**
 * Animated task glyphs: original 24×24 geometry, one per kind of work. Motion
 * lives in `styles/index.css` (`vel-*`), so it follows the theme tokens and
 * stops under `prefers-reduced-motion`.
 */
import type { ActivityKind } from "../lib/activity";

interface ActivityGlyphProps {
  kind: ActivityKind;
  size?: number;
  className?: string;
}

function Ring() {
  return (
    <>
      <circle cx="12" cy="12" r="9" className="vel-ring-track" />
      <circle cx="12" cy="12" r="9" pathLength={100} strokeDasharray="30 70" className="vel-ring-arc" />
      <circle cx="12" cy="12" r="2.2" className="vel-ring-core" />
    </>
  );
}

/** A feather quill gliding along the line it is inking. */
function Quill() {
  return (
    <>
      <path d="M2.5 21.5h14" pathLength={100} className="vel-ink" />
      <g className="vel-quill">
        <path d="M20.5 2.5c-4.8-.6-9.2.9-11.8 4.1-2.2 2.7-2.6 5.8-2.4 8.7 2.9.2 6-.3 8.5-2.5 3.2-2.7 5-6.2 5.7-10.3z" />
        <path d="M3.5 19.5 15 8" />
        <path d="M9 14.2h3.8" />
        <path d="M11.2 11.6h4.2" />
      </g>
    </>
  );
}

function Pencil() {
  return (
    <>
      <path d="M2.5 21.5h19" pathLength={100} className="vel-ink" />
      <g className="vel-pencil">
        <path d="M5 18.5h3.2L18.6 8.1 15.4 4.9 5 15.3z" />
        <path d="M13.6 6.7l3.2 3.2" />
      </g>
    </>
  );
}

function Page() {
  return (
    <>
      <path d="M6 3h8l4 4v14H6z" />
      <path d="M14 3v4h4" />
      <path d="M8.8 11h6.4" className="vel-page-line" />
      <path d="M8.8 14h6.4" className="vel-page-line vel-delay-1" />
      <path d="M8.8 17h4.4" className="vel-page-line vel-delay-2" />
      <path d="M7 10h10" className="vel-scan" />
    </>
  );
}

function Lens() {
  return (
    <g className="vel-lens">
      <circle cx="10.5" cy="10.5" r="6" />
      <path d="M15 15l5.5 5.5" />
    </g>
  );
}

function Prompt() {
  return (
    <>
      <path d="M4 7l5 5-5 5" />
      <rect x="12" y="15.5" width="8" height="2.6" className="vel-cursor" />
    </>
  );
}

function Globe() {
  return (
    <>
      <circle cx="12" cy="12" r="9" />
      <path d="M3 12h18" />
      <ellipse cx="12" cy="12" rx="4" ry="9" className="vel-meridian" />
    </>
  );
}

function Orbit() {
  return (
    <>
      <circle cx="12" cy="12" r="2.4" className="vel-solid" />
      <circle cx="12" cy="12" r="8.5" className="vel-ring-track" />
      <g className="vel-orbit">
        <circle cx="20.5" cy="12" r="1.8" className="vel-solid" />
        <circle cx="3.5" cy="12" r="1.3" className="vel-solid" />
      </g>
    </>
  );
}

function Checklist() {
  return (
    <>
      <path d="M4 7l1.6 1.6L8.4 5.6" pathLength={100} className="vel-tick" />
      <path d="M4 16l1.6 1.6 2.8-3" pathLength={100} className="vel-tick vel-delay-2" />
      <path d="M11.5 7H20" />
      <path d="M11.5 16H20" />
    </>
  );
}

function Hourglass() {
  return (
    <g className="vel-hourglass">
      <path d="M7 3h10M7 21h10" />
      <path d="M8 3c0 4.5 8 5 8 9s-8 4.5-8 9" />
      <path d="M16 3c0 4.5-8 5-8 9s8 4.5 8 9" />
    </g>
  );
}

function Squeeze() {
  return (
    <>
      <path d="M4 5h16" className="vel-squeeze-top" />
      <path d="M7 12h10" />
      <path d="M4 19h16" className="vel-squeeze-bottom" />
    </>
  );
}

function shapeFor(kind: ActivityKind) {
  switch (kind) {
    case "writing":
    case "responding":
      return <Quill />;
    case "editing":
      return <Pencil />;
    case "reading":
      return <Page />;
    case "searching":
      return <Lens />;
    case "terminal":
      return <Prompt />;
    case "web":
      return <Globe />;
    case "delegating":
      return <Orbit />;
    case "planning":
      return <Checklist />;
    case "waiting":
      return <Hourglass />;
    case "compacting":
      return <Squeeze />;
    case "thinking":
    case "tool":
      return <Ring />;
  }
}

export function ActivityGlyph({ kind, size = 16, className = "" }: ActivityGlyphProps) {
  return (
    <svg
      viewBox="0 0 24 24"
      width={size}
      height={size}
      fill="none"
      stroke="currentColor"
      strokeWidth={1.6}
      strokeLinecap="round"
      strokeLinejoin="round"
      aria-hidden="true"
      focusable="false"
      data-activity={kind}
      className={"vel-glyph shrink-0 overflow-visible " + className}
    >
      {shapeFor(kind)}
    </svg>
  );
}
