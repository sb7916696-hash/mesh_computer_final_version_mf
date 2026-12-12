import { useCallback, useEffect, useMemo, useState } from 'react'
import {
  api,
  formatRelative,
  isUnreachable,
  type BrowseResult,
  type ControllerLayout,
  type StreamClientSpec,
  type StreamGame,
  type StreamProbe,
  type StreamSession,
} from '../services/api'
import { useApi } from '../hooks/useApi'
import { Badge, Empty, ErrorNote, Icon, Loading, Panel, PanelHead, ScopeLabel } from './ui'

// ---------------------------------------------------------------------------
// Stream with mesh.
//
// The host picks a game (an .exe, or a folder that holds one), starts a
// session, and the room plays it. Video and input travel through Sunshine and
// Moonlight, which is what every real cloud-gaming stack does: the host
// encodes H.264/HEVC with the GPU, the client decodes and sends input back.
// Moonlight ships an armeabi-v7a build, so a 32-bit Android phone is a normal
// client here, not a special case.
//
// Everything below the session is honest about what is and is not installed on
// this machine: the probe reports Sunshine, the GPU encoder and the actual
// address to type, and refuses to claim "ready" when it is not.
// ---------------------------------------------------------------------------

/** Read this device's display, input and platform facts. The phone is the
 *  only source of truth for its own screen, so the layout maths asks it. */
function readClientSpec(): StreamClientSpec {
  const nav = typeof navigator !== 'undefined' ? navigator : undefined
  let screenW =
    typeof window !== 'undefined'
      ? Math.round(window.screen?.width || window.innerWidth || 1280)
      : 1280
  let screenH =
    typeof window !== 'undefined'
      ? Math.round(window.screen?.height || window.innerHeight || 720)
      : 720
  let dpr =
    typeof window !== 'undefined' && Number.isFinite(window.devicePixelRatio)
      ? window.devicePixelRatio
      : 1
  let refresh = 60

  // The Android shell can read these exactly; the browser cannot expose panel
  // refresh at all, so 60 is the honest default there.
  const bridge = (window as unknown as {
    MeshAndroid?: { getDisplayInfo?: () => string }
  }).MeshAndroid
  if (bridge?.getDisplayInfo) {
    try {
      const info = JSON.parse(bridge.getDisplayInfo()) as {
        width?: number
        height?: number
        density?: number
        refreshHz?: number
      }
      if (info.width && info.height && info.density) {
        screenW = Math.round(info.width / info.density)
        screenH = Math.round(info.height / info.density)
        dpr = info.density
      }
      if (info.refreshHz && info.refreshHz > 1) refresh = info.refreshHz
    } catch {
      // keep the browser's numbers
    }
  }

  const ua = nav?.userAgent ?? ''
  const platform = /Android/i.test(ua)
    ? 'android'
    : /iPhone|iPad|iPod/i.test(ua)
      ? 'ios'
      : /Windows/i.test(ua)
        ? 'windows'
        : /Mac OS X/i.test(ua)
          ? 'macos'
          : 'linux'
  const touch =
    typeof window !== 'undefined'
      ? 'ontouchstart' in window || (nav?.maxTouchPoints ?? 0) > 0
      : false
  const gamepad =
    typeof navigator !== 'undefined' && typeof navigator.getGamepads === 'function'
      ? Array.from(navigator.getGamepads()).some((p) => Boolean(p))
      : false
  return { width: screenW, height: screenH, dpr, touch, platform, gamepad, refresh_hz: refresh }
}

export default function StreamView({ isAdmin }: { isAdmin: boolean }) {
  const probeFetcher = useCallback(() => api.streamProbe(), [])
  const libraryFetcher = useCallback(() => api.streamLibrary(), [])
  const sessionFetcher = useCallback(() => api.streamSession(), [])

  const probe = useApi(probeFetcher, 15_000)
  const library = useApi(libraryFetcher, 0)
  const session = useApi(sessionFetcher, 4000)

  const [spec, setSpec] = useState<StreamClientSpec>(() => readClientSpec())
  const [layout, setLayout] = useState<ControllerLayout | null>(null)
  const [busy, setBusy] = useState<string | null>(null)
  const [error, setError] = useState<string | null>(null)
  const [notice, setNotice] = useState<string | null>(null)
  const [picking, setPicking] = useState(false)

  // Keep the device facts current: rotating the phone changes them, and the
  // overlay must follow without a reload.
  useEffect(() => {
    const update = () => setSpec(readClientSpec())
    window.addEventListener('resize', update)
    window.addEventListener('orientationchange', update)
    return () => {
      window.removeEventListener('resize', update)
      window.removeEventListener('orientationchange', update)
    }
  }, [])

  // The overlay is computed by the daemon from the spec above, so the numbers
  // on screen come from the same code that would drive a client.
  useEffect(() => {
    let cancelled = false
    api
      .streamController(spec)
      .then((result) => {
        if (!cancelled) setLayout(result)
      })
      .catch(() => {
        if (!cancelled) setLayout(null)
      })
    return () => {
      cancelled = true
    }
  }, [spec])

  const games = library.data?.games ?? []
  const live = session.data?.session ?? null
  const streaming = live?.state === 'active' || live?.state === 'game_only'

  async function run(label: string, action: () => Promise<unknown>, after?: () => void) {
    setBusy(label)
    setError(null)
    setNotice(null)
    try {
      await action()
      after?.()
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e))
    } finally {
      setBusy(null)
    }
  }

  const unreachable = isUnreachable(probe.error) || isUnreachable(library.error)

  // Stopping can come back with something the host must know: a launcher may
  // have started the game in a process Mesh-Compute does not own, so the
  // program is still open even though the session ended. Say so instead of
  // claiming the stream is closed.
  const stopStream = () =>
    void run(
      'stop',
      async () => {
        const result = await api.streamStop()
        if (result.session?.warning) setNotice(result.session.warning)
      },
      () => session.refetch(),
    )

  return (
    <div className="space-y-4">
      {error && <ErrorNote message={error} />}

      {notice && (
        <div
          className="flex items-start justify-between gap-3 rounded-md border px-3 py-2 text-[11.5px]"
          style={{ borderColor: 'var(--warn-line)', background: 'var(--warn-wash)', color: 'var(--warn)' }}
        >
          <span className="min-w-0">{notice}</span>
          <button type="button" onClick={() => setNotice(null)} className="btn-quiet btn-sm -my-0.5 shrink-0">
            Dismiss
          </button>
        </div>
      )}

      <div className="grid gap-4 xl:grid-cols-[minmax(0,1.05fr)_minmax(0,0.95fr)]">
        {/* --- Host side ------------------------------------------------ */}
        <div className="space-y-4">
          <Panel>
            <PanelHead
              title="Stream with mesh"
              detail={
                isAdmin
                  ? 'Run a game here; the room plays it over the network.'
                  : `Games stream from ${probe.data?.host_name ?? 'the host'}. You can play from this device.`
              }
              action={
                <Badge
                  tone={
                    probe.data?.ready
                      ? 'ok'
                      : unreachable
                        ? 'bad'
                        : probe.data
                          ? 'warn'
                          : 'neutral'
                  }
                >
                  {probe.data?.ready
                    ? 'host ready'
                    : unreachable
                      ? 'unreachable'
                      : probe.data
                        ? 'encoder missing'
                        : 'checking…'}
                </Badge>
              }
            />
            <HostCapability probe={probe.data ?? null} loading={probe.loading && !probe.data} />
          </Panel>

          <Panel>
            <PanelHead
              title="Game library"
              detail={
                isAdmin
                  ? "Point at a game's .exe, or at the folder that contains it."
                  : 'Games the host has made available to this room.'
              }
              action={
                <button
                  type="button"
                  onClick={() => setPicking(true)}
                  className="btn-secondary btn-sm"
                  disabled={!isAdmin}
                  title={isAdmin ? undefined : 'The game must run on the host machine'}
                >
                  <Icon name="plus" className="h-3.5 w-3.5" />
                  Add game
                </button>
              }
            />
            {library.data && games.length === 0 ? (
              <Empty
                title="No games yet"
                hint="Add a game executable or its folder. Nothing is installed or modified: Mesh-Compute only launches what you point it at."
              />
            ) : (
              <ul className="divide-y" style={{ borderColor: 'var(--line)' }}>
                {games.map((game) => (
                  <GameRow
                    key={game.id}
                    game={game}
                    live={live}
                    streaming={streaming}
                    busy={busy}
                    isAdmin={isAdmin}
                    onStart={() =>
                      void run(
                        `start:${game.id}`,
                        () => api.streamStart(game.id, spec),
                        () => session.refetch(),
                      )
                    }
                    onStop={stopStream}
                    onRemove={() =>
                      void run(
                        `remove:${game.id}`,
                        () => api.streamRemoveGame(game.id),
                        () => library.refetch(),
                      )
                    }
                  />
                ))}
              </ul>
            )}
          </Panel>

          {live && <LiveSessionCard session={live} onStop={stopStream} busy={busy === 'stop'} isAdmin={isAdmin} />}
        </div>

        {/* --- Player side --------------------------------------------- */}
        <div className="space-y-4">
          <Panel>
            <PanelHead
              title="Play from this device"
              detail="What this device reports, and the controls it will get."
              action={
                <Badge tone="neutral">
                  {layout?.profile.replace('_', ' ') ?? 'measuring'}
                </Badge>
              }
            />
            <div className="space-y-3 px-4 py-3">
              <p className="text-[11.5px] leading-relaxed" style={{ color: 'var(--ink-3)' }}>
                Open <strong>Moonlight</strong> on this device, add the host address below, and
                pick the game. Moonlight has a 32-bit Android build, so older phones work too.
              </p>
              <div
                className="flex items-center justify-between gap-3 rounded-md border px-3 py-2"
                style={{ borderColor: 'var(--line)', background: 'var(--surface-sunken)' }}
              >
                <div className="min-w-0">
                  <p className="text-[10px] uppercase tracking-[0.12em]" style={{ color: 'var(--ink-4)' }}>
                    Host address
                  </p>
                  <p className="mono mt-0.5 truncate text-[13px] font-semibold">
                    {live?.endpoint ?? probe.data?.address ?? '—'}
                  </p>
                </div>
                <CopyButton value={live?.endpoint ?? probe.data?.address ?? ''} />
              </div>
              <DeviceFacts spec={spec} />
            </div>
          </Panel>

          <Panel>
            <PanelHead
              title="Controls"
              detail="Generated from this device's own screen, not a fixed preset."
            />
            <div className="px-4 py-3">
              {!layout ? (
                <Loading label="Measuring this device…" />
              ) : (
                <>
                  <ControllerPreview layout={layout} />
                  <p className="mt-2 text-[10.5px] leading-snug" style={{ color: 'var(--ink-4)' }}>
                    Moonlight draws the live on-screen pad; this is the same layout computed from
                    this device's own screen, so you know where each control sits before you start.
                  </p>
                </>
              )}
            </div>
          </Panel>
        </div>
      </div>

      {picking && (
        <GamePicker
          onClose={() => setPicking(false)}
          onAdded={() => {
            setPicking(false)
            library.refetch()
          }}
        />
      )}
    </div>
  )
}

function HostCapability({ probe, loading }: { probe: StreamProbe | null; loading: boolean }) {
  if (loading) return <Loading label="Checking encoders on this host…" />
  if (!probe) {
    return (
      <Empty
        title="Cannot read the host"
        hint="The coordinator is not answering, so the encoder state is unknown."
      />
    )
  }
  return (
    <div className="space-y-3 px-4 py-3">
      <div className="grid gap-2 sm:grid-cols-2">
        <Fact label="Encoder" value={probe.sunshine_installed ? 'Sunshine installed' : 'Not installed'} tone={probe.sunshine_installed ? 'ok' : 'warn'} />
        <Fact label="GPU" value={probe.gpu_model || 'not reported'} />
        <Fact label="Hardware" value={probe.encoders.join(' · ')} />
        <Fact label="Codec" value={`${probe.codec.toUpperCase()} (universal)`} />
      </div>

      <div className="rounded-md border px-3 py-2" style={{ borderColor: 'var(--line)' }}>
        <p className="text-[10px] uppercase tracking-[0.12em]" style={{ color: 'var(--ink-4)' }}>
          Players connect to
        </p>
        <div className="mt-1 flex items-center justify-between gap-2">
          <p className="mono truncate text-[13px] font-semibold">{probe.address}</p>
          <CopyButton value={probe.address} />
        </div>
        {probe.lan_ips.length > 1 && (
          <p className="mono mt-1 truncate text-[10.5px]" style={{ color: 'var(--ink-3)' }}>
            also {probe.lan_ips.filter((ip) => !probe.address.startsWith(ip)).join(' · ')}
          </p>
        )}
      </div>

      <div className="rounded-md border px-3 py-2" style={{ borderColor: 'var(--line)' }}>
        <p className="text-[10px] uppercase tracking-[0.12em]" style={{ color: 'var(--ink-4)' }}>
          Stream direction
        </p>
        <ul className="mt-1.5 space-y-1 text-[11px] leading-snug">
          <li className="flex items-start justify-between gap-2">
            <span style={{ color: 'var(--ink-2)' }}>Desktop → desktop, phone, tablet, TV</span>
            <span className="shrink-0 font-medium" style={{ color: 'var(--ok)' }}>
              plays
            </span>
          </li>
          <li className="flex items-start justify-between gap-2">
            <span style={{ color: 'var(--ink-2)' }}>Phone → anywhere</span>
            <span className="shrink-0 font-medium" style={{ color: 'var(--ink-4)' }}>
              player only
            </span>
          </li>
        </ul>
        <p className="mt-1.5 text-[10.5px] leading-snug" style={{ color: 'var(--ink-3)' }}>
          A stream starts on the machine that runs the game. A phone joins one but never starts
          one: it has no game window to capture and no encoder to run.
        </p>
        <p className="mt-1.5 text-[10.5px] leading-snug" style={{ color: 'var(--ink-4)' }}>
          Players: {probe.player_platforms.join(' · ')}
        </p>
      </div>

      {probe.blockers.map((line) => (
        <div
          key={line}
          className="rounded-md border px-3 py-2 text-[11px] leading-relaxed"
          style={{ borderColor: 'var(--warn-line)', background: 'var(--warn-wash)', color: 'var(--warn)' }}
        >
          <p>{line}</p>
          {!probe.sunshine_installed && (
            // The only remaining step is installing the encoder. Names are
            // given, not hidden behind a "learn more" page, because a host
            // cannot finish this inside Mesh-Compute.
            <p className="mt-1.5">
              Install{' '}
              <a
                href="https://github.com/LizardByte/Sunshine/releases"
                target="_blank"
                rel="noreferrer"
                className="underline"
              >
                Sunshine
              </a>{' '}
              on this machine, then reopen this page. Players use Moonlight to connect.
            </p>
          )}
        </div>
      ))}

      <ul className="space-y-1">
        {probe.notes.map((note) => (
          <li key={note} className="flex gap-1.5 text-[10.5px] leading-snug" style={{ color: 'var(--ink-3)' }}>
            <span aria-hidden="true">·</span>
            <span>{note}</span>
          </li>
        ))}
      </ul>
    </div>
  )
}

function Fact({ label, value, tone }: { label: string; value: string; tone?: 'ok' | 'warn' }) {
  return (
    <div className="rounded-md border px-2.5 py-1.5" style={{ borderColor: 'var(--line)' }}>
      <p className="text-[10px] uppercase tracking-[0.12em]" style={{ color: 'var(--ink-4)' }}>
        {label}
      </p>
      <p
        className="mt-0.5 truncate text-[11.5px] font-medium"
        style={{ color: tone === 'warn' ? 'var(--warn)' : tone === 'ok' ? 'var(--ok)' : 'var(--ink)' }}
        title={value}
      >
        {value}
      </p>
    </div>
  )
}

function GameRow({
  game,
  live,
  streaming,
  busy,
  isAdmin,
  onStart,
  onStop,
  onRemove,
}: {
  game: StreamGame
  live: StreamSession | null
  streaming: boolean
  busy: string | null
  isAdmin: boolean
  onStart: () => void
  onStop: () => void
  onRemove: () => void
}) {
  const isLive = live?.game_id === game.id && streaming
  return (
    <li className="flex items-start gap-3 px-4 py-2.5">
      <span
        className="mt-0.5 flex h-7 w-7 shrink-0 items-center justify-center rounded-md"
        style={{ background: 'var(--surface-sunken)', color: 'var(--ink-2)' }}
      >
        <Icon name="play" className="h-3.5 w-3.5" />
      </span>
      <div className="min-w-0 flex-1">
        <div className="flex items-center gap-2">
          <p className="truncate text-[12.5px] font-semibold" title={game.name}>
            {game.name}
          </p>
          {isLive && <Badge tone="ok" dot>live</Badge>}
        </div>
        <p className="mono truncate text-[10px] " style={{ color: 'var(--ink-4)' }} title={game.exe}>
          {game.exe}
        </p>
      </div>
      <div className="flex shrink-0 items-center gap-1">
        {isLive ? (
          <button
            type="button"
            onClick={onStop}
            disabled={!isAdmin || busy === 'stop'}
            className="btn-secondary btn-sm"
            title={isAdmin ? undefined : 'Only the host can end the stream'}
          >
            {busy === 'stop' ? 'Stopping…' : 'Stop'}
          </button>
        ) : (
          <button
            type="button"
            onClick={onStart}
            disabled={!isAdmin || streaming || busy === `start:${game.id}`}
            className="btn-primary btn-sm"
            title={isAdmin ? undefined : 'Only the host can start a stream'}
          >
            {busy === `start:${game.id}` ? 'Starting…' : 'Stream'}
          </button>
        )}
        <button
          type="button"
          onClick={onRemove}
          className="btn-quiet btn-sm"
          disabled={!isAdmin || isLive}
          title={isAdmin ? 'Remove from library' : undefined}
        >
          Remove
        </button>
      </div>
    </li>
  )
}

function LiveSessionCard({
  session,
  onStop,
  busy,
  isAdmin,
}: {
  session: StreamSession
  onStop: () => void
  busy: boolean
  isAdmin: boolean
}) {
  const live = session.state === 'active' || session.state === 'game_only'
  return (
    <Panel>
      <PanelHead
        title="Live session"
        detail={`${session.game_name} · started ${formatRelative(session.started_at_ms)}`}
        action={
          <Badge tone={session.state === 'active' ? 'ok' : session.state === 'game_only' ? 'warn' : 'neutral'}>
            {session.state.replace('_', ' ')}
          </Badge>
        }
      />
      <div className="space-y-2 px-4 py-3">
        <div className="grid gap-2 sm:grid-cols-3">
          <Fact label="Stream" value={`${session.width}×${session.height} @ ${session.fps}`} />
          <Fact label="Bitrate" value={`${(session.bitrate_kbps / 1000).toFixed(1)} Mbps`} />
          <Fact label="Codec" value={session.codec.toUpperCase()} />
        </div>
        {session.warning && (
          <p
            className="rounded-md border px-3 py-2 text-[11px] leading-relaxed"
            style={{ borderColor: 'var(--warn-line)', background: 'var(--warn-wash)', color: 'var(--warn)' }}
          >
            {session.warning}
          </p>
        )}
        {live && (
          <button
            type="button"
            onClick={onStop}
            disabled={!isAdmin || busy}
            className="btn-secondary btn-sm"
            title={isAdmin ? undefined : 'Only the host can end the stream'}
          >
            {busy ? 'Stopping…' : 'Stop the stream'}
          </button>
        )}
      </div>
    </Panel>
  )
}

function DeviceFacts({ spec }: { spec: StreamClientSpec }) {
  const landscape = spec.width >= spec.height
  return (
    <div className="flex flex-wrap items-center gap-x-3 gap-y-1 text-[10.5px]" style={{ color: 'var(--ink-3)' }}>
      <span className="mono">
        {spec.width}×{spec.height}
      </span>
      <span aria-hidden="true">·</span>
      <span>@{spec.dpr.toFixed(spec.dpr % 1 === 0 ? 0 : 1)}×</span>
      <span aria-hidden="true">·</span>
      <span>{spec.platform}</span>
      <span aria-hidden="true">·</span>
      <span>{landscape ? 'landscape' : 'portrait'}</span>
      <span aria-hidden="true">·</span>
      <span>{spec.touch ? 'touch' : 'pointer'}</span>
      <span aria-hidden="true">·</span>
      <span>{Math.round(spec.refresh_hz)} Hz</span>
      {spec.gamepad && (
        <>
          <span aria-hidden="true">·</span>
          <span style={{ color: 'var(--ok)' }}>gamepad detected</span>
        </>
      )}
    </div>
  )
}

/** Draws the overlay the daemon computed, at the aspect ratio this device uses. */
function ControllerPreview({ layout }: { layout: ControllerLayout }) {
  const [vx, vy, vw, vh] = layout.video_rect
  // Preview canvas: width fixed, height from the device's own ratio.
  const canvasW = 340
  const canvasH = Math.round(canvasW / Math.max(layout.aspect_ratio, 0.4))

  const shape = (kind: string) => {
    if (kind === 'button') return '9999px'
    if (kind === 'stick') return '9999px'
    if (kind === 'dpad') return '8px'
    if (kind === 'shoulder' || kind === 'trigger') return '6px'
    return '6px'
  }

  return (
    <div className="space-y-3">
      <div
        className="relative mx-auto overflow-hidden rounded-lg border"
        style={{
          width: canvasW,
          maxWidth: '100%',
          height: canvasH,
          borderColor: 'var(--line-strong)',
          background: '#0d1117',
        }}
      >
        {/* video window */}
        <div
          className="absolute flex items-center justify-center"
          style={{
            left: `${vx * 100}%`,
            top: `${vy * 100}%`,
            width: `${vw * 100}%`,
            height: `${vh * 100}%`,
            background:
              'repeating-linear-gradient(135deg, #121a26 0 10px, #141d2b 10px 20px)',
          }}
        >
          <span className="text-[9px] uppercase tracking-[0.18em]" style={{ color: '#5f6f88' }}>
            game video
          </span>
        </div>

        {layout.controls.map((c) => (
          <div
            key={c.id}
            className="absolute flex items-center justify-center border text-[9px] font-semibold"
            style={{
              left: `${c.x * 100}%`,
              top: `${c.y * 100}%`,
              width: `${c.w * 100}%`,
              height: `${c.h * 100}%`,
              borderRadius: shape(c.kind),
              borderColor: 'rgba(226,236,250,0.42)',
              background: 'rgba(226,236,250,0.14)',
              color: '#dce7f7',
              backdropFilter: 'blur(1px)',
            }}
            title={`${c.label} → ${c.action}`}
          >
            {c.label}
          </div>
        ))}
      </div>

      <div className="flex flex-wrap items-center justify-between gap-2 text-[10.5px]" style={{ color: 'var(--ink-3)' }}>
        <span>
          {layout.controls.length} controls · {canvasW}×{canvasH} preview
        </span>
        <span className="mono">target ≥ {Math.round(layout.touch_target_px)}px</span>
      </div>

      {layout.recommend_landscape && (
        <p
          className="rounded-md border px-3 py-2 text-[11px]"
          style={{ borderColor: 'var(--accent-line)', background: 'var(--accent-wash)', color: 'var(--accent-ink)' }}
        >
          Rotate to landscape for the full two-thumb layout.
        </p>
      )}

      <ul className="space-y-1">
        {layout.notes.map((note) => (
          <li key={note} className="flex gap-1.5 text-[10.5px] leading-snug" style={{ color: 'var(--ink-3)' }}>
            <span aria-hidden="true">·</span>
            <span>{note}</span>
          </li>
        ))}
      </ul>
    </div>
  )
}

function CopyButton({ value }: { value: string }) {
  const [copied, setCopied] = useState(false)
  return (
    <button
      type="button"
      onClick={async () => {
        try {
          await navigator.clipboard.writeText(value)
          setCopied(true)
          setTimeout(() => setCopied(false), 1400)
        } catch {
          setCopied(false)
        }
      }}
      disabled={!value}
      className="btn-quiet btn-sm shrink-0"
    >
      <Icon name="copy" className="h-3.5 w-3.5" />
      {copied ? 'Copied' : 'Copy'}
    </button>
  )
}

/** A small folder browser so the host can point at a game without typing. */
function GamePicker({ onClose, onAdded }: { onClose: () => void; onAdded: () => void }) {
  const [browse, setBrowse] = useState<BrowseResult | null>(null)
  const [error, setError] = useState<string | null>(null)
  const [busy, setBusy] = useState(false)

  const load = useCallback(async (path: string) => {
    setBusy(true)
    setError(null)
    try {
      setBrowse(await api.streamBrowse(path))
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e))
    } finally {
      setBusy(false)
    }
  }, [])

  useEffect(() => {
    void load('')
  }, [load])

  const add = async (path: string) => {
    setBusy(true)
    setError(null)
    try {
      await api.streamAddGame(path)
      onAdded()
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e))
      setBusy(false)
    }
  }

  const folders = useMemo(() => browse?.entries.filter((e) => e.is_dir) ?? [], [browse])
  const exeCount = browse?.executables.length ?? 0

  return (
    <div
      className="fixed inset-0 z-50 flex items-center justify-center px-4 py-6"
      style={{ background: 'rgba(16,18,24,0.45)' }}
      role="dialog"
      aria-modal="true"
    >
      <div
        className="flex max-h-[80vh] w-full max-w-[620px] flex-col overflow-hidden rounded-lg border bg-white"
        style={{ borderColor: 'var(--line)', boxShadow: '0 18px 40px rgba(16,18,24,0.22)' }}
      >
        <div className="flex items-start justify-between gap-3 border-b px-4 py-3" style={{ borderColor: 'var(--line)' }}>
          <div className="min-w-0">
            <ScopeLabel>Add a game</ScopeLabel>
            <p className="mono mt-1 truncate text-[11.5px]" title={browse?.path || 'drives'}>
              {browse?.path || 'This PC'}
            </p>
          </div>
          <button type="button" onClick={onClose} className="btn-quiet btn-sm -mr-1" aria-label="Close">
            ✕
          </button>
        </div>

        <div className="flex flex-wrap items-center gap-2 border-b px-4 py-2" style={{ borderColor: 'var(--line)' }}>
          <button
            type="button"
            className="btn-secondary btn-sm"
            disabled={!browse || browse.parent === null || busy}
            onClick={() => void load(browse?.parent ?? '')}
          >
            Up
          </button>
          {exeCount > 0 && (
            <span className="text-[10.5px]" style={{ color: 'var(--ink-3)' }}>
              {exeCount} executable{exeCount === 1 ? '' : 's'} in this folder
            </span>
          )}
          <span className="ml-auto text-[10.5px]" style={{ color: 'var(--ink-4)' }}>
            Pick the game's .exe, or add this folder
          </span>
        </div>

        {error && (
          <div className="px-4 pt-3">
            <ErrorNote message={error} />
          </div>
        )}

        <div className="min-h-0 flex-1 overflow-y-auto px-2 py-2">
          {busy && !browse ? (
            <Loading label="Reading folders…" />
          ) : (
            <ul>
              {folders.map((entry) => (
                <li key={entry.path}>
                  <button
                    type="button"
                    onClick={() => void load(entry.path)}
                    className="flex w-full items-center gap-2 rounded px-2 py-1.5 text-left text-[12px] hover:bg-[var(--surface-sunken)]"
                  >
                    <span aria-hidden="true" style={{ color: 'var(--ink-4)' }}>▸</span>
                    <span className="truncate">{entry.name}</span>
                  </button>
                </li>
              ))}
              {(browse?.executables ?? []).map((entry) => (
                <li key={entry.path}>
                  <button
                    type="button"
                    onClick={() => void add(entry.path)}
                    disabled={busy}
                    className="flex w-full items-center gap-2 rounded px-2 py-1.5 text-left text-[12px] hover:bg-[var(--accent-wash)]"
                  >
                    <Icon name="play" className="h-3 w-3 shrink-0" />
                    <span className="truncate">{entry.name}</span>
                  </button>
                </li>
              ))}
              {browse && folders.length === 0 && exeCount === 0 && (
                <p className="px-3 py-6 text-center text-[11.5px]" style={{ color: 'var(--ink-3)' }}>
                  Nothing here. Go up and pick another folder.
                </p>
              )}
            </ul>
          )}
        </div>

        <div className="flex items-center justify-between gap-2 border-t px-4 py-3" style={{ borderColor: 'var(--line)' }}>
          <span className="truncate text-[10.5px]" style={{ color: 'var(--ink-4)' }}>
            Folders are only read, never modified.
          </span>
          <div className="flex gap-2">
            <button type="button" onClick={onClose} className="btn-secondary btn-sm">
              Cancel
            </button>
            <button
              type="button"
              className="btn-primary btn-sm"
              disabled={!browse?.path || busy}
              onClick={() => browse?.path && void add(browse.path)}
            >
              {busy ? 'Adding…' : 'Add this folder'}
            </button>
          </div>
        </div>
      </div>
    </div>
  )
}
