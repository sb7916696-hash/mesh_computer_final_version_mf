/**
 * Hand-rolled 24×24 stroke icon set (spec 16 §Aesthetics: no icon dependency,
 * crisp 1px strokes at 14px). Every glyph is original geometry.
 */
import type { SVGProps } from "react";

export type IconName =
  | "plus"
  | "folder"
  | "chevron-right"
  | "chevron-down"
  | "chevron-up"
  | "chevrons-up-down"
  | "file"
  | "terminal"
  | "search"
  | "globe"
  | "task"
  | "list"
  | "help"
  | "sparkle"
  | "settings"
  | "x"
  | "check"
  | "alert"
  | "play"
  | "stop"
  | "fork"
  | "trash"
  | "sun"
  | "moon"
  | "panel-left"
  | "panel-right"
  | "expand"
  | "collapse"
  | "send"
  | "brain"
  | "paperclip"
  | "loader"
  | "dots"
  | "code"
  | "clock"
  | "shield"
  | "refresh"
  | "edit"
  | "square"
  | "type"
  | "target";

const PATHS: Record<IconName, string[]> = {
  plus: ["M12 5v14", "M5 12h14"],
  folder: ["M3 7.5A1.5 1.5 0 0 1 4.5 6h4l2 2.5h9A1.5 1.5 0 0 1 21 10v7.5A1.5 1.5 0 0 1 19.5 19h-15A1.5 1.5 0 0 1 3 17.5z"],
  "chevron-right": ["M9 5l7 7-7 7"],
  "chevron-down": ["M5 9l7 7 7-7"],
  "chevron-up": ["M5 15l7-7 7 7"],
  "chevrons-up-down": ["M8 8l4-4 4 4", "M8 16l4 4 4-4"],
  file: ["M14 3H7a1 1 0 0 0-1 1v16a1 1 0 0 0 1 1h10a1 1 0 0 0 1-1V7z", "M14 3v4h4"],
  terminal: ["M5 7l4.5 5L5 17", "M13 17h6"],
  search: ["M10.5 3.5a7 7 0 1 0 0 14 7 7 0 0 0 0-14", "M15.6 15.6L21 21"],
  globe: ["M12 3a9 9 0 1 0 0 18 9 9 0 0 0 0-18", "M3 12h18", "M12 3c-3.2 4-3.2 14 0 18", "M12 3c3.2 4 3.2 14 0 18"],
  task: ["M12 3l8 4.5-8 4.5-8-4.5z", "M4 12.5l8 4.5 8-4.5", "M4 16.5l8 4.5 8-4.5"],
  list: ["M8 6h12", "M8 12h12", "M8 18h12", "M4 6h.01", "M4 12h.01", "M4 18h.01"],
  help: ["M12 3a9 9 0 1 0 0 18 9 9 0 0 0 0-18", "M9.4 9.4a2.6 2.6 0 1 1 3.7 2.4c-.8.4-1.1 1-1.1 1.8", "M12 17h.01"],
  sparkle: ["M12 3l1.9 4.9L19 9.7l-4.9 1.9L12 16.5l-1.9-4.9L5.2 9.7l4.9-1.8z", "M18.5 16.5l.8 2 2 .8-2 .8-.8 2-.8-2-2-.8 2-.8z"],
  settings: ["M4 7h9", "M17 7h3", "M4 12h4", "M12 12h8", "M4 17h11", "M19 17h1", "M15 5v4", "M10 10v4", "M17 15v4"],
  x: ["M6 6l12 12", "M18 6L6 18"],
  check: ["M5 12.5l4.5 4.5L19 7"],
  alert: ["M12 4l9 16H3z", "M12 10v4", "M12 17h.01"],
  play: ["M8 5l11 7-11 7z"],
  stop: ["M7 7h10v10H7z"],
  fork: ["M8 4v9a4 4 0 0 0 4 4h5", "M14 14l3 3-3 3", "M6 4h4"],
  trash: ["M4 7h16", "M9 7V4h6v3", "M6 7l1 13h10l1-13"],
  sun: ["M12 8a4 4 0 1 0 0 8 4 4 0 0 0 0-8", "M12 2v2", "M12 20v2", "M2 12h2", "M20 12h2", "M5 5l1.5 1.5", "M17.5 17.5L19 19", "M19 5l-1.5 1.5", "M6.5 17.5L5 19"],
  moon: ["M20 14.5A8.5 8.5 0 0 1 9.5 4a8.5 8.5 0 1 0 10.5 10.5z"],
  "panel-left": ["M4 5h16v14H4z", "M9 5v14"],
  "panel-right": ["M4 5h16v14H4z", "M15 5v14"],
  expand: ["M4 9V4h5", "M20 15v5h-5", "M15 4h5v5", "M9 20H4v-5"],
  collapse: ["M9 4v5H4", "M15 20v-5h5", "M20 9h-5V4", "M4 15h5v5"],
  send: ["M4 12l16-8-6.5 16-2.5-6.5z", "M11.5 13.5L20 4"],
  brain: ["M12 5a3 3 0 0 0-5.2 2A3 3 0 0 0 5 13a3 3 0 0 0 2.2 4.1A3 3 0 0 0 12 19z", "M12 5a3 3 0 0 1 5.2 2A3 3 0 0 1 19 13a3 3 0 0 1-2.2 4.1A3 3 0 0 1 12 19z", "M12 5v14"],
  paperclip: ["M20 11l-8 8a4 4 0 0 1-6-6l8-8a3 3 0 1 1 4 4l-8 8a1.5 1.5 0 0 1-2-2l7-7"],
  loader: ["M12 3a9 9 0 0 1 9 9"],
  dots: ["M6 12h.01", "M12 12h.01", "M18 12h.01"],
  code: ["M9 7l-5 5 5 5", "M15 7l5 5-5 5"],
  clock: ["M12 3a9 9 0 1 0 0 18 9 9 0 0 0 0-18", "M12 7v5l3 2"],
  shield: ["M12 3l8 3v6c0 5-3.5 8-8 9-4.5-1-8-4-8-9V6z", "M9 12l2 2 4-4"],
  refresh: ["M20 12a8 8 0 1 1-2.4-5.7", "M20 4v5h-5"],
  edit: ["M4 20h4l10-10-4-4L4 16z", "M13.5 6.5l4 4"],
  square: ["M5 5h14v14H5z"],
  type: ["M5 6V5h14v1", "M12 5v14", "M9 19h6"],
  target: ["M12 3v3", "M12 18v3", "M3 12h3", "M18 12h3", "M12 8a4 4 0 1 0 0 8 4 4 0 0 0 0-8"],
};

export interface IconProps extends Omit<SVGProps<SVGSVGElement>, "name"> {
  name: IconName;
  size?: number;
}

export function Icon({ name, size = 14, strokeWidth = 1.6, className, ...rest }: IconProps) {
  return (
    <svg
      viewBox="0 0 24 24"
      width={size}
      height={size}
      fill="none"
      stroke="currentColor"
      strokeWidth={strokeWidth}
      strokeLinecap="round"
      strokeLinejoin="round"
      aria-hidden="true"
      focusable="false"
      className={className}
      {...rest}
    >
      {PATHS[name].map((d, index) => (
        <path key={index} d={d} />
      ))}
    </svg>
  );
}
