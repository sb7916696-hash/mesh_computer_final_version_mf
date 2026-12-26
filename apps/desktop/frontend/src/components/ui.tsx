import type { ReactNode } from 'react'

// ---------------------------------------------------------------------------
// Shared primitives for the control plane.
//
// The surface is deliberately flat: hairline borders, small radii, one accent
// colour. Nothing here uses gradients, blur or translucency, which keeps
// WebView2 repaints cheap and, more importantly, keeps attention on the data.
// ---------------------------------------------------------------------------

export function Logo({ className = 'h-8 w-8' }: { className?: string }) {
  return (
    <svg viewBox="0 0 32 32" className={className} aria-hidden="true">
      {/* A fixed colour: the mark sits on both light and dark surfaces. */}
      <rect width="32" height="32" rx="9" fill="#4f5bd5" />
      <g stroke="#ffffff" strokeOpacity="0.85" strokeWidth="1.4" fill="none">
        <path d="M16 9 L9 22 H23 Z" />
      </g>
      <g fill="#ffffff">
        <circle cx="16" cy="9" r="2.1" />
        <circle cx="9" cy="22" r="2.1" />
        <circle cx="23" cy="22" r="2.1" />
      </g>
    </svg>
  )
}

export function Panel({
  children,
  className = '',
}: {
  children: ReactNode
  className?: string
}) {
  return <section className={`panel ${className}`}>{children}</section>
}

export function PanelHead({
  title,
  detail,
  action,
}: {
  title: string
  detail?: string
  action?: ReactNode
}) {
  return (
    <div className="panel-head">
      <div className="min-w-0">
        <h3 className="panel-title">{title}</h3>
        {detail && <p className="panel-sub">{detail}</p>}
      </div>
      {action && <div className="shrink-0">{action}</div>}
    </div>
  )
}

/** Section label above a group of rows. */
export function ScopeLabel({ children, className = '' }: { children: ReactNode; className?: string }) {
  return <p className={`scope-head ${className}`}>{children}</p>
}

const TONES = {
  neutral: { bg: 'var(--surface-sunken)', fg: 'var(--ink-2)', bd: 'var(--line)' },
  accent: { bg: 'var(--accent-wash)', fg: 'var(--accent-ink)', bd: 'var(--accent-line)' },
  ok: { bg: 'var(--ok-wash)', fg: 'var(--ok)', bd: 'var(--ok-line)' },
  warn: { bg: 'var(--warn-wash)', fg: 'var(--warn)', bd: 'var(--warn-line)' },
  bad: { bg: 'var(--bad-wash)', fg: 'var(--bad)', bd: 'var(--bad-line)' },
} as const

export type Tone = keyof typeof TONES

export function Badge({
  children,
  tone = 'neutral',
  dot = false,
}: {
  children: ReactNode
  tone?: Tone
  dot?: boolean
}) {
  const t = TONES[tone]
  return (
    <span
      className="chip"
      style={{ background: t.bg, color: t.fg, boxShadow: `inset 0 0 0 1px ${t.bd}` }}
    >
      {dot && (
        <span
          className="inline-block h-1.5 w-1.5 rounded-full"
          style={{ background: t.fg, opacity: 0.85 }}
        />
      )}
      {children}
    </span>
  )
}

/** Status dot plus label, used for service health in the title bar. */
export function StatusDot({ state }: { state: 'ok' | 'warn' | 'bad' | 'idle' }) {
  const color =
    state === 'ok'
      ? 'var(--ok)'
      : state === 'warn'
        ? 'var(--warn)'
        : state === 'bad'
          ? 'var(--bad)'
          : 'var(--ink-4)'
  return (
    <span
      className="inline-block h-[7px] w-[7px] shrink-0 rounded-full"
      style={{ background: color }}
    />
  )
}

/** Thin meter. Colour is earned: only the constrained case leaves neutral. */
export function Meter({
  value,
  tone = 'accent',
  className = '',
}: {
  value: number
  tone?: 'accent' | 'ok' | 'warn' | 'bad' | 'neutral'
  className?: string
}) {
  const clamped = Math.min(100, Math.max(0, Number.isFinite(value) ? value : 0))
  const color =
    tone === 'ok'
      ? 'var(--ok)'
      : tone === 'warn'
        ? 'var(--warn)'
        : tone === 'bad'
          ? 'var(--bad)'
          : tone === 'neutral'
            ? 'var(--ink-4)'
            : 'var(--accent)'
  return (
    <div className={`h-[7px] w-full overflow-hidden rounded-full ${className}`} style={{ background: 'var(--track)' }}>
      <div
        className="h-full rounded-full transition-[width] duration-300"
        style={{ width: `${clamped}%`, background: color }}
      />
    </div>
  )
}

/** Single figure with a caption. No card, no icon: the number is the point. */
export function Figure({
  label,
  value,
  hint,
}: {
  label: string
  value: ReactNode
  hint?: ReactNode
}) {
  return (
    <div className="px-5 py-4">
      <p className="scope-head">{label}</p>
      <p className="mt-2 text-[27px] font-semibold leading-none tracking-tight" style={{ color: 'var(--ink)' }}>
        {value}
      </p>
      {hint && (
        <p className="mt-1.5 text-[11px]" style={{ color: 'var(--ink-3)' }}>
          {hint}
        </p>
      )}
    </div>
  )
}

export function KeyValue({
  label,
  value,
  mono = false,
}: {
  label: string
  value: ReactNode
  mono?: boolean
}) {
  return (
    <div
      className="flex items-baseline justify-between gap-4 border-b py-1.5 last:border-0"
      style={{ borderColor: 'var(--hairline)' }}
    >
      <span className="shrink-0 text-[11.5px]" style={{ color: 'var(--ink-3)' }}>
        {label}
      </span>
      <span
        className={`min-w-0 text-right text-[12px] [overflow-wrap:anywhere] ${mono ? 'mono' : 'font-medium'}`}
        style={{ color: 'var(--ink)' }}
      >
        {value || <span style={{ color: 'var(--ink-4)' }}>—</span>}
      </span>
    </div>
  )
}

export function Empty({ title, hint }: { title: string; hint?: string }) {
  return (
    <div className="px-4 py-10 text-center">
      <p className="text-[12.5px] font-medium" style={{ color: 'var(--ink-2)' }}>
        {title}
      </p>
      {hint && (
        <p className="mx-auto mt-1 max-w-md text-[11.5px] leading-relaxed" style={{ color: 'var(--ink-3)' }}>
          {hint}
        </p>
      )}
    </div>
  )
}

export function Loading({ label = 'Reading…' }: { label?: string }) {
  return (
    <div className="flex items-center gap-2 px-4 py-8 text-[12px]" style={{ color: 'var(--ink-3)' }}>
      <span className="h-1.5 w-1.5 animate-pulse rounded-full" style={{ background: 'var(--accent)' }} />
      {label}
    </div>
  )
}

export function ErrorNote({ message }: { message: string }) {
  return (
    <div
      className="rounded-md border px-3 py-2 text-[11.5px] break-words"
      style={{ borderColor: 'var(--bad-line)', background: 'var(--bad-wash)', color: 'var(--bad)' }}
    >
      {message}
    </div>
  )
}

/**
 * A value the service does not report. The em dash is the value; `reason`
 * explains why it is missing and is shown as a tooltip so the table stays
 * readable.
 */
export function Unavailable({ reason }: { reason: string }) {
  return (
    <span title={reason} className="cursor-help" style={{ color: 'var(--ink-4)' }}>
      —
    </span>
  )
}

export function stateTone(state: string): Tone {
  switch (state.toUpperCase()) {
    case 'RUNNING':
    case 'ASSIGNED':
    case 'LEASED':
    case 'ADMITTED':
    case 'OFFLOADED':
      return 'accent'
    case 'COMPLETED':
    case 'FINISHED':
      return 'ok'
    case 'FAILED':
    case 'ABANDONED':
      return 'bad'
    case 'CANCELLED':
    case 'PENDING':
      return 'neutral'
    default:
      return 'warn'
  }
}

export function nodeTone(status: string): Tone {
  switch (status.toLowerCase()) {
    case 'online':
      return 'ok'
    case 'suspect':
      return 'warn'
    case 'offline':
      return 'bad'
    default:
      return 'neutral'
  }
}

export const ICONS: Record<string, string> = {
  dashboard: 'M4 13h6V4H4v9Zm0 7h6v-5H4v5Zm10 0h6V11h-6v9Zm0-16v5h6V4h-6Z',
  tasks: 'M5 4h14v16H5zM8 9h8M8 13h8M8 17h5',
  agent:
    'M6 9h12a1 1 0 0 1 1 1v8a1 1 0 0 1-1 1H6a1 1 0 0 1-1-1v-8a1 1 0 0 1 1-1Zm6-5v5M9.5 13.5h.01M14.5 13.5h.01M9 17h6',
  settings:
    'M12 15a3 3 0 1 0 0-6 3 3 0 0 0 0 6Zm8-3a8 8 0 0 0-.1-1l2-1.5-2-3.4-2.3 1a8 8 0 0 0-1.7-1L15.5 3h-4l-.4 2.6a8 8 0 0 0-1.7 1l-2.3-1-2 3.4L7 11a8 8 0 0 0 0 2l-2 1.5 2 3.4 2.3-1a8 8 0 0 0 1.7 1l.4 2.6h4l.4-2.6a8 8 0 0 0 1.7-1l2.3 1 2-3.4-2-1.5c.1-.3.1-.7.1-1Z',
  copy: 'M9 9h10v10H9zM5 15V5h10',
  refresh: 'M20 12a8 8 0 1 1-2.3-5.6M20 4v5h-5',
  pause: 'M9 5v14M15 5v14',
  play: 'M8 5l11 7-11 7V5Z',
  check: 'M5 12.5 9.5 17 19 7',
  alert: 'M12 8v5m0 3.5v.5M12 3l9 17H3L12 3Z',
  logout: 'M15 4h4v16h-4M11 8l-4 4 4 4M7 12h8',
  plus: 'M12 5v14M5 12h14',
  stream:
    'M4 6h16v10H4zM9 9.5l4 2.5-4 2.5v-5ZM8 20h8',
}

export function Icon({
  name,
  className = 'h-4 w-4',
}: {
  name: keyof typeof ICONS | string
  className?: string
}) {
  return (
    <svg
      viewBox="0 0 24 24"
      className={className}
      fill="none"
      stroke="currentColor"
      strokeWidth="1.6"
      strokeLinecap="round"
      strokeLinejoin="round"
      aria-hidden="true"
    >
      <path d={ICONS[name] ?? ICONS.dashboard} />
    </svg>
  )
}
