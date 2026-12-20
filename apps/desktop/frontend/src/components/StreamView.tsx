import { useCallback, useEffect, useMemo, useRef, useState } from 'react'
import {
  api,
  formatRelative,
  getBrowserCoordinator,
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
// Stream with mesh — built-in cloud gaming inside one Mesh-Compute app.
//
// The host laptop runs and captures the game (like an LLM server), and any
// joined phone plays it directly inside the Mesh-Compute app with native
// multi-touch controls (Shooter / Gamepad / Touch Mouse) and live audio.
// ---------------------------------------------------------------------------

type ControlPreset = 'shooter' | 'gamepad' | 'mouse'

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

  const bridge = window.MeshAndroid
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
      // keep browser numbers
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
  const library = useApi(libraryFetcher, 4000)
  const session = useApi(sessionFetcher, 4000)

  const [spec, setSpec] = useState<StreamClientSpec>(() => readClientSpec())
  const [layout, setLayout] = useState<ControllerLayout | null>(null)
  const [preset, setPreset] = useState<ControlPreset>('shooter')
  const [busy, setBusy] = useState<string | null>(null)
  const [error, setError] = useState<string | null>(null)
  const [notice, setNotice] = useState<string | null>(null)
  const [picking, setPicking] = useState(false)
  const [browserPlaying, setBrowserPlaying] = useState<{ gameName: string } | null>(null)

  useEffect(() => {
    const update = () => setSpec(readClientSpec())
    window.addEventListener('resize', update)
    window.addEventListener('orientationchange', update)
    return () => {
      window.removeEventListener('resize', update)
      window.removeEventListener('orientationchange', update)
    }
  }, [])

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

  const launchPlayer = (gameId: string, gameName: string) => {
    if (window.MeshAndroid?.openGamePlayer) {
      const nodeId = localStorage.getItem('mesh_node_id') || ''
      window.MeshAndroid.openGamePlayer(
        getBrowserCoordinator(),
        gameId,
        gameName,
        nodeId,
        preset,
      )
    } else if (api.isDesktop) {
      void api.openPlayer(gameName)
    } else {
      setBrowserPlaying({ gameName })
    }
  }

  const handlePlayGame = (game: StreamGame) => {
    void run(
      `play:${game.id}`,
      async () => {
        const res = await api.streamPlay(game.id, spec)
        await session.refetch()
        launchPlayer(res.session.game_id, res.session.game_name)
      },
    )
  }

  const stopStream = () =>
    void run(
      'stop',
      async () => {
        const result = await api.streamStop()
        if (result.session?.warning) setNotice(result.session.warning)
      },
      () => session.refetch(),
    )

  const unreachable = isUnreachable(probe.error) || isUnreachable(library.error)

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

      {/* Prominent Live Cloud Stream banner for players */}
      {live && streaming && (
        <div
          className="flex flex-wrap items-center justify-between gap-3 rounded-lg border px-4 py-3"
          style={{ borderColor: 'var(--ok)', background: 'var(--surface)' }}
        >
          <div className="min-w-0 flex-1">
            <div className="flex items-center gap-2">
              <Badge tone="ok" dot>live on host</Badge>
              <p className="truncate text-[13.5px] font-semibold">{live.game_name}</p>
            </div>
            <p className="mt-0.5 text-[11px]" style={{ color: 'var(--ink-3)' }}>
              {live.width}×{live.height} @ {live.fps} FPS · Ready to play inside this app
            </p>
          </div>
          <div className="flex items-center gap-2">
            {!isAdmin && (
              <button
                type="button"
                onClick={() => launchPlayer(live.game_id, live.game_name)}
                className="btn-primary btn-sm"
              >
                <Icon name="play" className="h-3.5 w-3.5" />
                Play Now
              </button>
            )}
            {isAdmin && (
              <button
                type="button"
                onClick={stopStream}
                disabled={busy === 'stop'}
                className="btn-secondary btn-sm"
              >
                {busy === 'stop' ? 'Stopping…' : 'Stop Stream'}
              </button>
            )}
          </div>
        </div>
      )}

      <div className="grid gap-4 xl:grid-cols-[minmax(0,1.05fr)_minmax(0,0.95fr)]">
        {/* --- Host & Game Library -------------------------------------- */}
        <div className="space-y-4">
          <Panel>
            <PanelHead
              title="Game library"
              detail={
                isAdmin
                  ? 'Detected and added games on this PC. Mobile devices play them from here.'
                  : `Games available from ${probe.data?.host_name ?? 'the host laptop'}. Tap Play to launch on this phone.`
              }
              action={
                <div className="flex items-center gap-1.5">
                  {isAdmin && (
                    <>
                      <button
                        type="button"
                        onClick={() =>
                          void run('scan', () => api.streamScan(), () => library.refetch())
                        }
                        className="btn-secondary btn-sm"
                        disabled={busy === 'scan'}
                        title="Scan Steam, Epic, Games folders, and emulators"
                      >
                        {busy === 'scan' ? 'Scanning…' : 'Detect games'}
                      </button>
                      <button
                        type="button"
                        onClick={() => setPicking(true)}
                        className="btn-primary btn-sm"
                      >
                        <Icon name="plus" className="h-3.5 w-3.5" />
                        Add game
                      </button>
                    </>
                  )}
                  {!isAdmin && (
                    <Badge tone={games.length > 0 ? 'ok' : 'neutral'}>
                      {games.length} {games.length === 1 ? 'game' : 'games'}
                    </Badge>
                  )}
                </div>
              }
            />

            {!isAdmin && games.length > 0 && (
              <div
                className="flex flex-wrap items-center justify-between gap-2 border-b px-4 py-2 text-[11px]"
                style={{ borderColor: 'var(--line)', background: 'var(--surface-sunken)' }}
              >
                <span style={{ color: 'var(--ink-3)' }}>Touch controls preset:</span>
                <div className="flex gap-1">
                  {([
                    ['shooter', 'Shooter (PUBG / FF)'],
                    ['gamepad', 'Gamepad'],
                    ['mouse', 'Touch Mouse'],
                  ] as const).map(([key, label]) => (
                    <button
                      key={key}
                      type="button"
                      onClick={() => setPreset(key)}
                      className={preset === key ? 'btn-primary btn-sm' : 'btn-quiet btn-sm'}
                    >
                      {label}
                    </button>
                  ))}
                </div>
              </div>
            )}

            {library.data && games.length === 0 ? (
              <Empty
                title="No games detected yet"
                hint={
                  isAdmin
                    ? 'Click "Detect games" to scan Steam/Epic/Games folders, or "Add game" to pick any .exe.'
                    : 'Waiting for the host laptop to detect or add games.'
                }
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
                    onPlay={() => handlePlayGame(game)}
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

          <Panel>
            <PanelHead
              title="Cloud game server"
              detail={
                isAdmin
                  ? 'Runs games on this laptop; joined phones play inside Mesh-Compute.'
                  : `Connected to ${probe.data?.host_name ?? 'host'}.`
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
                    ? 'server ready'
                    : unreachable
                      ? 'unreachable'
                      : 'checking…'}
                </Badge>
              }
            />
            <HostCapability probe={probe.data ?? null} loading={probe.loading && !probe.data} />
          </Panel>

          {live && <LiveSessionCard session={live} onStop={stopStream} busy={busy === 'stop'} isAdmin={isAdmin} />}
        </div>

        {/* --- Player side --------------------------------------------- */}
        <div className="space-y-4">
          <Panel>
            <PanelHead
              title="Play on this device"
              detail="All-in-one built-in player — no extra app needed."
              action={
                <Badge tone="neutral">
                  {layout?.profile.replace('_', ' ') ?? 'measuring'}
                </Badge>
              }
            />
            <div className="space-y-3 px-4 py-3">
              <p className="text-[11.5px] leading-relaxed" style={{ color: 'var(--ink-3)' }}>
                Tap <strong>Play</strong> on any game in the library. The game runs on the host
                laptop while video, audio, and touch controls stream directly inside{' '}
                <strong>Mesh-Compute</strong>.
              </p>
              <DeviceFacts spec={spec} />
            </div>
          </Panel>

          <Panel>
            <PanelHead
              title="Touch & control layout"
              detail="Scaled to this device's screen and refresh rate."
            />
            <div className="px-4 py-3">
              {!layout ? (
                <Loading label="Measuring this device…" />
              ) : (
                <>
                  <ControllerPreview layout={layout} />
                  <p className="mt-2 text-[10.5px] leading-snug" style={{ color: 'var(--ink-4)' }}>
                    Inside the player you can switch anytime between Shooter (left stick + drag camera + Fire/Scope/Jump), Gamepad, and direct Touch Mouse.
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

      {browserPlaying && (
        <BrowserStreamPlayer
          gameName={browserPlaying.gameName}
          onClose={() => {
            void api.streamInput([{ type: 'release_all' }]).catch(() => {})
            setBrowserPlaying(null)
          }}
        />
      )}
    </div>
  )
}

function HostCapability({ probe, loading }: { probe: StreamProbe | null; loading: boolean }) {
  if (loading) return <Loading label="Checking host stream engine…" />
  if (!probe) {
    return (
      <Empty
        title="Cannot read the host"
        hint="The coordinator is not answering, so the server state is unknown."
      />
    )
  }
  return (
    <div className="space-y-3 px-4 py-3">
      <div className="grid gap-2 sm:grid-cols-2">
        <Fact label="Stream engine" value="Built-in Mesh Stream" tone="ok" />
        <Fact label="GPU" value={probe.gpu_model || 'Standard display capture'} />
        <Fact label="Path" value={probe.encoders.join(' · ')} />
        <Fact label="Players" value="Mesh-Compute Mobile & Web" />
      </div>

      {probe.blockers.map((line) => (
        <div
          key={line}
          className="rounded-md border px-3 py-2 text-[11px] leading-relaxed"
          style={{ borderColor: 'var(--warn-line)', background: 'var(--warn-wash)', color: 'var(--warn)' }}
        >
          <p>{line}</p>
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
  onPlay,
  onStart,
  onStop,
  onRemove,
}: {
  game: StreamGame
  live: StreamSession | null
  streaming: boolean
  busy: string | null
  isAdmin: boolean
  onPlay: () => void
  onStart: () => void
  onStop: () => void
  onRemove: () => void
}) {
  const isLive = live?.game_id === game.id && streaming
  const otherLive = streaming && !isLive
  return (
    <li className="flex items-start gap-3 px-4 py-2.5">
      <span
        className="mt-0.5 flex h-7 w-7 shrink-0 items-center justify-center rounded-md"
        style={{ background: 'var(--surface-sunken)', color: 'var(--ink-2)' }}
      >
        <Icon name="play" className="h-3.5 w-3.5" />
      </span>
      <div className="min-w-0 flex-1">
        <div className="flex flex-wrap items-center gap-1.5">
          <p className="truncate text-[12.5px] font-semibold" title={game.name}>
            {game.name}
          </p>
          {isLive && <Badge tone="ok" dot>live</Badge>}
          {game.source === 'detected' && <Badge tone="neutral">detected</Badge>}
        </div>
        <p className="mono truncate text-[10px]" style={{ color: 'var(--ink-4)' }} title={game.exe}>
          {game.exe}
        </p>
      </div>
      <div className="flex shrink-0 items-center gap-1">
        {!isAdmin ? (
          <button
            type="button"
            onClick={onPlay}
            disabled={otherLive || busy === `play:${game.id}`}
            className="btn-primary btn-sm"
            title={otherLive ? 'Another game is currently streaming on the host' : 'Play on this device'}
          >
            <Icon name="play" className="h-3 w-3" />
            {busy === `play:${game.id}` ? 'Starting…' : isLive ? 'Join & Play' : 'Play'}
          </button>
        ) : isLive ? (
          <button
            type="button"
            onClick={onStop}
            disabled={busy === 'stop'}
            className="btn-secondary btn-sm"
          >
            {busy === 'stop' ? 'Stopping…' : 'Stop'}
          </button>
        ) : (
          <button
            type="button"
            onClick={onStart}
            disabled={streaming || busy === `start:${game.id}`}
            className="btn-primary btn-sm"
          >
            {busy === `start:${game.id}` ? 'Starting…' : 'Stream'}
          </button>
        )}
        {isAdmin && (
          <button
            type="button"
            onClick={onRemove}
            className="btn-quiet btn-sm"
            disabled={isLive}
            title="Remove from library"
          >
            Remove
          </button>
        )}
      </div>
    </li>
  )
}

/** Browser/desktop fallback player when running outside the Android native shell. */
export function BrowserStreamPlayer({ gameName, onClose }: { gameName: string; onClose: () => void }) {
  const imgRef = useRef<HTMLImageElement | null>(null)
  const [target, setTarget] = useState<{ base: string; nodeId: string } | null>(null)
  useEffect(() => {
    void api.playerTarget().then(setTarget)
  }, [])
  // The host needs a moment to start the game and find its window, so a first
  // request can arrive before there is anything to show. Retry quietly instead
  // of leaving a broken-image icon on a black screen.
  const [attempt, setAttempt] = useState(0)
  const [live, setLive] = useState(false)
  const src = target
    ? `${target.base}/api/v1/stream/mjpeg?w=1280&h=720&fps=30&q=62&node_id=${encodeURIComponent(target.nodeId)}&t=${attempt}`
    : undefined
  useEffect(() => {
    if (live) return
    const timer = setInterval(() => setAttempt((n) => n + 1), 5000)
    return () => clearInterval(timer)
  }, [live])

  const sendAbs = (clientX: number, clientY: number) => {
    const el = imgRef.current
    if (!el) return
    const rect = el.getBoundingClientRect()
    if (rect.width <= 0 || rect.height <= 0) return
    const x = Math.max(0, Math.min(1, (clientX - rect.left) / rect.width))
    const y = Math.max(0, Math.min(1, (clientY - rect.top) / rect.height))
    void api.streamInput([{ type: 'mouse_move_abs', x, y }]).catch(() => {})
  }

  useEffect(() => {
    const onKey = (e: KeyboardEvent, down: boolean) => {
      // Ctrl+Shift+Q leaves. Escape belongs to the game or app.
      if (e.ctrlKey && e.shiftKey && e.key.toUpperCase() === 'Q' && down) {
        onClose()
        return
      }
      e.preventDefault()
      const code = e.key.length === 1 ? e.key.toUpperCase() : e.key.toUpperCase()
      void api.streamInput([{ type: 'key', code, down }]).catch(() => {})
    }
    const downH = (e: KeyboardEvent) => onKey(e, true)
    const upH = (e: KeyboardEvent) => onKey(e, false)
    window.addEventListener('keydown', downH)
    window.addEventListener('keyup', upH)
    return () => {
      window.removeEventListener('keydown', downH)
      window.removeEventListener('keyup', upH)
    }
  }, [onClose])

  return (
    <div className="fixed inset-0 z-50 flex flex-col bg-black">
      <button
        type="button"
        onClick={onClose}
        title={`Leave ${gameName} (Ctrl+Shift+Q)`}
        className="btn-secondary btn-sm absolute right-2 top-2 z-10 opacity-30 hover:opacity-100"
      >
        Exit
      </button>
      <div className="flex min-h-0 flex-1 items-center justify-center overflow-hidden">
        {!live && (
          <div className="absolute text-[13px] text-slate-300">
            Starting the game on the host and waiting for its first frame…
          </div>
        )}
        <img
          ref={imgRef}
          key={attempt}
          src={src}
          onLoad={() => setLive(true)}
          onError={() => setLive(false)}
          alt={gameName}
          className="max-h-full max-w-full select-none object-contain"
          draggable={false}
          onMouseMove={(e) => sendAbs(e.clientX, e.clientY)}
          onMouseDown={(e) => {
            sendAbs(e.clientX, e.clientY)
            const button = e.button === 2 ? 'right' : e.button === 1 ? 'middle' : 'left'
            void api.streamInput([{ type: 'mouse_button', button, down: true }]).catch(() => {})
          }}
          onMouseUp={(e) => {
            const button = e.button === 2 ? 'right' : e.button === 1 ? 'middle' : 'left'
            void api.streamInput([{ type: 'mouse_button', button, down: false }]).catch(() => {})
          }}
          onWheel={(e) => void api.streamInput([{ type: 'mouse_wheel', delta: e.deltaY < 0 ? 1 : -1 }]).catch(() => {})}
          onContextMenu={(e) => e.preventDefault()}
        />
      </div>
    </div>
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
          <Fact label="Protocol" value={session.codec} />
        </div>
        {session.warning && (
          <p
            className="rounded-md border px-3 py-2 text-[11px] leading-relaxed"
            style={{ borderColor: 'var(--warn-line)', background: 'var(--warn-wash)', color: 'var(--warn)' }}
          >
            {session.warning}
          </p>
        )}
        {live && isAdmin && (
          <button
            type="button"
            onClick={onStop}
            disabled={busy}
            className="btn-secondary btn-sm"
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

function ControllerPreview({ layout }: { layout: ControllerLayout }) {
  const [vx, vy, vw, vh] = layout.video_rect
  const canvasW = 340
  const canvasH = Math.round(canvasW / Math.max(layout.aspect_ratio, 0.4))

  const shape = (kind: string) => {
    if (kind === 'button') return '9999px'
    if (kind === 'stick') return '9999px'
    if (kind === 'dpad') return '8px'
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

  const [asApp, setAsApp] = useState(false)

  const add = async (path: string) => {
    setBusy(true)
    setError(null)
    try {
      await api.streamAddGame(path, asApp)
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
            <label className="mt-1 flex items-center gap-1.5 text-[11.5px]"><input type="checkbox" checked={asApp} onChange={(e) => setAsApp(e.target.checked)} />This is an app (Blender, editor): use real mouse and keyboard. It takes over this laptop's screen while in use.</label>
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
