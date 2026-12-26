import { useCallback, useEffect, useRef, useState } from 'react'
import { Navigate, NavLink, Route, Routes, useLocation, useNavigate } from 'react-router-dom'
import NetworkGatewayView from './components/NetworkGatewayView'
import OverviewView from './components/OverviewView'
import TasksView from './components/TasksView'
import NodesView from './components/NodesView'
import SettingsView from './components/SettingsView'
import StreamView from './components/StreamView'
import { Icon, Logo, StatusDot } from './components/ui'
import {
  AGENT_DOWN_LINE,
  api,
  getBrowserCoordinator,
  isUnauthorized,
  isUnreachable,
  shortId,
  type SafetyState,
  type SettingsView as SettingsViewPayload,
} from './services/api'
import { useApi } from './hooks/useApi'

// ---------------------------------------------------------------------------
// Shell: persistent navigation once this device is in a room, plus the two
// global safety controls. Everything about membership lives in the sidebar so
// the content area is only ever about work.
// ---------------------------------------------------------------------------

const NAV: Array<{ to: string; label: string; icon: string; end: boolean }> = [
  { to: '/', label: 'Overview', icon: 'dashboard', end: true },
  { to: '/tasks', label: 'Tasks', icon: 'tasks', end: false },
  { to: '/stream', label: 'Stream', icon: 'stream', end: false },
  { to: '/nodes', label: 'Nodes', icon: 'agent', end: false },
  { to: '/settings', label: 'Settings', icon: 'settings', end: false },
]

const TITLES: Record<string, string> = {
  '/': 'Overview',
  '/overview': 'Overview',
  '/tasks': 'Tasks',
  '/stream': 'Stream',
  '/nodes': 'Nodes',
  '/settings': 'Settings',
}

export default function App() {
  const location = useLocation()
  const navigate = useNavigate()
  const scroller = useRef<HTMLElement | null>(null)

  const identityFetcher = useCallback(() => api.agentIdentity(), [])
  const statusFetcher = useCallback(() => api.agentStatus(), [])
  const clusterFetcher = useCallback(
    () =>
      api.coordinatorCluster(
        typeof window !== 'undefined' ? localStorage.getItem('mesh_node_id') : null,
      ),
    [],
  )
  const settingsFetcher = useCallback(() => api.settings(), [])
  const sessionFetcher = useCallback(() => api.networkSession(), [])
  const streamSummaryFetcher = useCallback(() => api.streamSummary(), [])

  const identity = useApi(identityFetcher, 10_000)
  const agent = useApi(statusFetcher, 2000)
  const cluster = useApi(clusterFetcher, 5000)
  const settings = useApi(settingsFetcher, 0)
  const session = useApi(sessionFetcher, 4000)
  const streamSummary = useApi(streamSummaryFetcher, 4000)

  const [settingsView, setSettingsView] = useState<SettingsViewPayload | null>(null)
  const [safetyOverride, setSafetyOverride] = useState<SafetyState | null>(null)
  const [safetyBusy, setSafetyBusy] = useState<'pause' | 'resume' | 'panic' | null>(null)
  const [safetyError, setSafetyError] = useState<string | null>(null)
  const [booted, setBooted] = useState(false)

  const [isNetworkJoined, setIsNetworkJoined] = useState<boolean>(() => {
    return localStorage.getItem('mesh_network_joined') === 'true'
  })

  const [disconnectToast, setDisconnectToast] = useState<string | null>(null)
  const hadSuccessfulClusterRef = useRef(false)
  const consecutiveDownRef = useRef(0)
  // When a room was last created or joined. Readings fetched around that moment
  // can still describe the state before it ("closed", "standalone") and arrive
  // late, so room status is not acted on for a short while.
  const joinedAtRef = useRef(0)

  useEffect(() => {
    if (cluster.data) {
      hadSuccessfulClusterRef.current = true
    }
  }, [cluster.data])

  // The splash is a short, honest wait: it disappears as soon as both services
  // have answered, and never holds the window for longer than 1.2s.
  useEffect(() => {
    if (booted) return
    if (agent.data && cluster.data) {
      setBooted(true)
      return
    }
    const timer = setTimeout(() => setBooted(true), 1200)
    return () => clearTimeout(timer)
  }, [booted, agent.data, cluster.data])

  useEffect(() => {
    if (settings.data) setSettingsView(settings.data)
  }, [settings.data])

  useEffect(() => {
    if (agent.data?.safety) setSafetyOverride(agent.data.safety)
  }, [agent.data?.safety])

  const agentNodeId = agent.data?.node_id ?? identity.data?.node_id ?? null
  const currentSafety = safetyOverride ?? agent.data?.safety ?? null
  const isObserveOnly = Boolean(currentSafety?.observe_only || currentSafety?.paused)
  const isPanic = Boolean(currentSafety?.panic || currentSafety?.mode === 'panic')
  const agentDown = api.isDesktop && isUnreachable(agent.error)
  const agentRejected = api.isDesktop && isUnauthorized(agent.error)
  const coordinatorDown = isUnreachable(cluster.error)
  const coordinatorRejected = isUnauthorized(cluster.error)

  async function handleTogglePause() {
    const action = isObserveOnly ? 'resume' : 'pause'
    setSafetyBusy(action)
    setSafetyError(null)
    try {
      const resp = isObserveOnly
        ? await api.agentResume('operator resumed mesh from desktop top bar')
        : await api.agentPause('operator paused mesh from desktop top bar')
      if (resp?.safety) setSafetyOverride(resp.safety)
      agent.refetch()
    } catch (e) {
      setSafetyError(e instanceof Error ? e.message : String(e))
    } finally {
      setSafetyBusy(null)
    }
  }

  async function handlePanicSafeMode() {
    setSafetyBusy('panic')
    setSafetyError(null)
    try {
      const resp = await api.agentPanic('panic safe mode engaged from desktop top bar')
      if (resp?.safety) setSafetyOverride(resp.safety)
      agent.refetch()
    } catch (e) {
      setSafetyError(e instanceof Error ? e.message : String(e))
    } finally {
      setSafetyBusy(null)
    }
  }

  useEffect(() => {
    scroller.current?.scrollTo({ top: 0 })
  }, [location.pathname])

  function afterSettingsSaved(next: SettingsViewPayload) {
    setSettingsView(next)
    settings.refetch()
    identity.refetch()
    agent.refetch()
    cluster.refetch()
  }

  async function handleLeaveRoom() {
    try {
      await api.leaveNetwork()
    } catch {
      // ignore
    }
    localStorage.removeItem('mesh_network_joined')
    localStorage.removeItem('mesh_network_role')
    localStorage.removeItem('mesh_room_name')
    setIsNetworkJoined(false)
    hadSuccessfulClusterRef.current = false
    consecutiveDownRef.current = 0
    settings.refetch()
    identity.refetch()
    agent.refetch()
    session.refetch()
    cluster.refetch()
  }

  // Every launch: make sure Windows actually lets other devices reach this one.
  // This used to sit in the join screen, so a device that was already joined
  // never checked again and a rule that had been removed went unnoticed until a
  // peer failed to connect. Asking is once per launch, and declining only lasts
  // until the next launch.
  const firewallChecked = useRef(false)
  useEffect(() => {
    if (!api.isDesktop || firewallChecked.current) return
    firewallChecked.current = true
    void (async () => {
      try {
        const status = await api.firewallStatus()
        if (!status.reachable) await api.requestFirewallAccess()
      } catch {
        // An unreadable firewall is not evidence of a blocked one, and a
        // failure here must never keep the app from starting.
      }
    })()
  }, [])

  const triggerRoomClosed = useCallback(() => {
    setDisconnectToast('The host closed this room. You have been disconnected.')
    void handleLeaveRoom()
  }, [])

  // Workers on Android keep their lease by pulsing the coordinator and execute offloaded tasks.
  useEffect(() => {
    if (!isNetworkJoined || api.isDesktop) return

    const nodeId = localStorage.getItem('mesh_node_id')
    if (!nodeId) return

    const coord = getBrowserCoordinator()
    window.MeshAndroid?.startMobileWorker?.(coord, nodeId)

    const sendPulse = () => {
      api.sendHeartbeat(nodeId).catch(() => {})
    }

    sendPulse()
    const pulseTimer = setInterval(sendPulse, 5000)
    return () => {
      clearInterval(pulseTimer)
    }
  }, [isNetworkJoined])

  useEffect(() => {
    if (disconnectToast) {
      const timer = setTimeout(() => {
        setDisconnectToast(null)
      }, 10000)
      return () => clearTimeout(timer)
    }
  }, [disconnectToast])

  // A launch that remembers being "joined" while the coordinator reports no
  // room (the previous session ended it, or it was reinstalled) must start at
  // the gateway, not resume a network that no longer exists.
  useEffect(() => {
    if (!booted || !isNetworkJoined || !cluster.data) return
    if (Date.now() - joinedAtRef.current < 12_000) return
    if (cluster.data.status?.toLowerCase() === 'standalone') {
      localStorage.removeItem('mesh_network_joined')
      localStorage.removeItem('mesh_network_role')
      localStorage.removeItem('mesh_room_name')
      setIsNetworkJoined(false)
    }
  }, [booted, isNetworkJoined, cluster.data])

  useEffect(() => {
    if (!booted || !isNetworkJoined) {
      consecutiveDownRef.current = 0
      return
    }

    const roomStatus =
      Date.now() - joinedAtRef.current < 12_000 ? undefined : cluster.data?.status?.toLowerCase()
    if (
      roomStatus === 'closed' ||
      roomStatus === 'dissolved' ||
      roomStatus === 'ended' ||
      roomStatus === 'terminated'
    ) {
      triggerRoomClosed()
      return
    }

    if (hadSuccessfulClusterRef.current && !document.hidden) {
      if (coordinatorDown) {
        consecutiveDownRef.current += 1
        if (consecutiveDownRef.current >= 4) {
          triggerRoomClosed()
        }
      } else {
        consecutiveDownRef.current = 0
      }
    }
  }, [booted, isNetworkJoined, coordinatorDown, cluster.data, triggerRoomClosed])

  const title = TITLES[location.pathname] ?? 'Overview'
  const roomName = cluster.data?.room_name || localStorage.getItem('mesh_room_name') || 'Room'
  const coordinatorUrl = settingsView?.coordinator_url ?? ''
  const isWorkerRole =
    settingsView?.network_role === 'WORKER' || localStorage.getItem('mesh_network_role') === 'WORKER'
  const isAdmin =
    Boolean(session.data?.is_admin || (!api.isDesktop && localStorage.getItem('mesh_network_role') === 'ADMIN')) &&
    !isWorkerRole
  // Workers see work, not host configuration. Settings is the host's
  // console: ports, data directory, reset. A worker only needs to leave.
  // Each laptop's own settings: what it may send, and what it keeps for itself.
  const navItems = api.isDesktop ? NAV : NAV.filter((item) => item.to !== '/settings')
  const streamLiveSession = streamSummary.data?.session ?? null
  const streamIsLive =
    streamLiveSession?.state === 'active' || streamLiveSession?.state === 'game_only'
  const streamGameCount = streamSummary.data?.game_count ?? 0
  const streamRevision = streamSummary.data?.revision ?? 0
  const [streamAlert, setStreamAlert] = useState<{ title: string; gameId?: string; gameName?: string; live: boolean } | null>(null)
  const lastNotifiedKeyRef = useRef<string>('')

  useEffect(() => {
    ;(window as unknown as { __meshOpenTab?: (tab: string) => void }).__meshOpenTab = (tab: string) => {
      navigate('/' + tab.replace(/^\/+/, ''))
    }
    const pending = window.MeshAndroid?.consumePendingTab?.()
    if (pending) {
      navigate('/' + pending.replace(/^\/+/, ''))
    }
    return () => {
      delete (window as unknown as { __meshOpenTab?: (tab: string) => void }).__meshOpenTab
    }
  }, [navigate])

  useEffect(() => {
    if (!isNetworkJoined || !streamSummary.data) return
    if (!streamIsLive && streamGameCount === 0) {
      lastNotifiedKeyRef.current = ''
      setStreamAlert(null)
      return
    }
    if (streamIsLive && streamLiveSession) {
      const key = `live:${streamLiveSession.session_id}`
      if (lastNotifiedKeyRef.current !== key) {
        lastNotifiedKeyRef.current = key
        const title = `${streamLiveSession.game_name} is live on host`
        setStreamAlert({
          title,
          gameId: streamLiveSession.game_id,
          gameName: streamLiveSession.game_name,
          live: true,
        })
        if (!api.isDesktop) {
          window.MeshAndroid?.notifyGameStream?.(
            title,
            'Tap to play directly on your phone',
            streamLiveSession.game_id,
          )
        }
      }
      return
    }
    if (streamGameCount > 0) {
      const key = `games:${streamRevision}:${streamGameCount}`
      if (lastNotifiedKeyRef.current !== key && !lastNotifiedKeyRef.current.startsWith('live:')) {
        lastNotifiedKeyRef.current = key
        const firstGame = streamSummary.data.games?.[0]
        const title =
          streamGameCount === 1 && firstGame
            ? `Game detected on host: ${firstGame.name}`
            : `${streamGameCount} games ready to stream on host`
        setStreamAlert({
          title,
          gameId: firstGame?.id,
          gameName: firstGame?.name,
          live: false,
        })
        if (!api.isDesktop) {
          window.MeshAndroid?.notifyGameStream?.(
            title,
            'Open Stream tab and tap Play to launch on your phone',
            firstGame?.id ?? '',
          )
        }
      }
    }
  }, [isNetworkJoined, streamSummary.data, streamIsLive, streamLiveSession, streamGameCount, streamRevision])

  const online = cluster.data?.online_nodes ?? null
  const total = cluster.data?.node_count ?? null

  // -------------------------------------------------------------------------
  // First run: no room yet. The gateway owns the whole window.
  // -------------------------------------------------------------------------
  if (!isNetworkJoined) {
    return (
      <div className="h-full w-full overflow-y-auto overflow-x-hidden" style={{ background: 'var(--canvas)', color: 'var(--ink)' }}>
        {!booted && <BootScreen agentReady={Boolean(agent.data)} coordinatorReady={Boolean(cluster.data)} />}
        <NetworkGatewayView
          nodeId={agentNodeId}
          notice={disconnectToast}
          onClearNotice={() => setDisconnectToast(null)}
          onJoined={() => {
            joinedAtRef.current = Date.now()
            setDisconnectToast(null)
            setIsNetworkJoined(true)
            hadSuccessfulClusterRef.current = false
            consecutiveDownRef.current = 0
            settings.refetch()
            identity.refetch()
            agent.refetch()
            session.refetch()
            cluster.refetch()
          }}
        />
      </div>
    )
  }

  // -------------------------------------------------------------------------
  // In a room.
  // -------------------------------------------------------------------------
  return (
    <div
      className="relative flex h-full w-full overflow-hidden"
      style={{ background: 'var(--canvas)', color: 'var(--ink)' }}
    >
      <aside className="sidebar hidden h-full w-[232px] shrink-0 flex-col md:flex">
        <div className="flex items-center gap-2.5 px-4 pb-4 pt-5">
          <Logo className="h-8 w-8" />
          <div className="min-w-0">
            <p className="text-[14px] font-semibold leading-none">Mesh-Compute</p>
            <p className="mt-1 text-[10.5px]" style={{ color: 'var(--ink-3)' }}>
              {isAdmin ? 'Host console' : 'Worker console'}
            </p>
          </div>
        </div>

        {/* Room identity. Deliberately plain: name, role, counts, join code. */}
        <div
          className="mx-3 rounded-xl border px-3 py-3"
          style={{ borderColor: 'var(--line)', background: 'var(--hover)' }}
        >
          <div className="flex items-start justify-between gap-2">
            <p className="min-w-0 truncate text-[12.5px] font-semibold" title={roomName}>
              {roomName}
            </p>
            <span className="mt-1">
              <StatusDot state={coordinatorDown ? 'bad' : cluster.data ? 'ok' : 'idle'} />
            </span>
          </div>
          <p className="mt-1 text-[10.5px]" style={{ color: 'var(--ink-3)' }}>
            {coordinatorDown
              ? 'Coordinator unreachable'
              : cluster.data
                ? 'Coordinator online'
                : 'Reading coordinator…'}
          </p>
          <div className="mt-2 grid grid-cols-2 gap-2 text-[10.5px]" style={{ color: 'var(--ink-3)' }}>
            <div>
              <span className="mono text-[12px] font-semibold" style={{ color: 'var(--ink)' }}>
                {online !== null && total !== null ? `${online}/${total}` : '—'}
              </span>
              <p>devices</p>
            </div>
            <div>
              <span className="mono text-[12px] font-semibold" style={{ color: 'var(--ink)' }}>
                {cluster.data ? cluster.data.task_count : '—'}
              </span>
              <p>tasks</p>
            </div>
          </div>

          {isAdmin && session.data?.pairing_code?.code && (
            <div
              className="mt-2.5 rounded border px-2 py-1.5"
              style={{ borderColor: 'var(--accent-line)', background: 'var(--accent-wash)' }}
            >
              <p className="text-[9.5px] font-semibold uppercase" style={{ color: 'var(--accent-ink)', letterSpacing: '0.08em' }}>
                Join code
              </p>
              <p className="mono mt-0.5 select-all text-[15px] font-bold tracking-[0.16em]" style={{ color: 'var(--accent-ink)' }}>
                {session.data.pairing_code.code}
              </p>
            </div>
          )}
        </div>

        <nav className="mt-4 space-y-1 px-3">
          {navItems.map((item) => {
            const showStreamBadge = item.to === '/stream' && (streamIsLive || streamGameCount > 0)
            return (
              <NavLink
                key={item.to}
                to={item.to}
                end={item.end}
                className={({ isActive }) => `nav-item ${isActive ? 'nav-item-active' : ''}`}
              >
                <Icon name={item.icon} className="h-4 w-4 shrink-0" />
                <span className="flex-1">{item.label}</span>
                {showStreamBadge && (
                  <span
                    className="rounded-full px-1.5 py-0.5 text-[9.5px] font-bold leading-none"
                    style={{
                      background: streamIsLive ? 'var(--ok)' : 'var(--accent)',
                      color: '#ffffff',
                    }}
                  >
                    {streamIsLive ? 'LIVE' : streamGameCount}
                  </span>
                )}
              </NavLink>
            )
          })}
        </nav>

        <div className="mt-auto px-3 pb-3">
          <div className="rule mb-2.5" />
          <dl className="space-y-1 text-[10.5px]" style={{ color: 'var(--ink-3)' }}>
            <div className="flex items-baseline justify-between gap-2">
              <dt>Coordinator</dt>
              <dd className="mono truncate" style={{ color: 'var(--ink-2)' }} title={coordinatorUrl}>
                {coordinatorUrl.replace(/^https?:\/\//, '') || 'not set'}
              </dd>
            </div>
            <div className="flex items-baseline justify-between gap-2">
              <dt>This device</dt>
              <dd className="mono truncate" style={{ color: 'var(--ink-2)' }}>
                {agentNodeId ? shortId(agentNodeId, 14) : 'no identity'}
              </dd>
            </div>
            <div className="flex items-baseline justify-between gap-2">
              <dt>Agent</dt>
              <dd className="mono" style={{ color: 'var(--ink-2)' }}>
                127.0.0.1:{settingsView?.agent_port ?? '—'}
              </dd>
            </div>
          </dl>
          <button type="button" onClick={handleLeaveRoom} className="btn-secondary btn-sm mt-2.5 w-full">
            {isAdmin ? 'Close room & go standalone' : 'Quit network'}
          </button>
        </div>
      </aside>

      <div className="flex h-full min-w-0 flex-1 flex-col">
        <header
          className="flex h-[60px] shrink-0 items-center gap-2 border-b px-3 md:gap-3 md:px-6"
          style={{ background: 'var(--surface)', borderColor: 'var(--line)' }}
        >
          <div className="min-w-0">
            <h1 className="text-[17px] font-semibold leading-none tracking-tight">{title}</h1>
            <p className="mt-1 truncate text-[10.5px]" style={{ color: 'var(--ink-3)' }}>
              {roomName}
              {cluster.data?.cluster_id ? (
                <>
                  {' · '}
                  <span className="mono">{shortId(cluster.data.cluster_id, 10)}</span>
                </>
              ) : null}
            </p>
          </div>

          <div className="ml-auto flex items-center gap-2">
            <div className="mr-1 hidden items-center gap-3 text-[11px] lg:flex" style={{ color: 'var(--ink-3)' }}>
              <span className="flex items-center gap-1.5">
                <StatusDot state={agentDown ? 'bad' : agent.data ? 'ok' : 'idle'} />
                {agentDown ? 'Agent down' : agent.data ? 'Agent up' : 'Agent ?'}
              </span>
              <span className="flex items-center gap-1.5">
                <StatusDot
                  state={coordinatorDown ? 'bad' : cluster.data ? 'ok' : coordinatorRejected ? 'warn' : 'idle'}
                />
                {coordinatorDown ? 'Coordinator down' : cluster.data ? 'Coordinator up' : 'Coordinator ?'}
              </span>
            </div>

            {!isAdmin && (
              <button
                type="button"
                onClick={() => void handleLeaveRoom()}
                className="btn-secondary hidden md:inline-flex"
                title="Disconnect this device from the room"
              >
                <Icon name="logout" className="h-3.5 w-3.5" />
                Quit network
              </button>
            )}
            {isAdmin && (
            <>
            <button
              type="button"
              disabled={safetyBusy !== null || agentDown}
              onClick={() => void handleTogglePause()}
              title={
                isObserveOnly
                  ? 'Resume offloading and scheduling'
                  : 'Pause offloading; tasks stay local'
              }
              className="btn-secondary"
            >
              <Icon name={isObserveOnly ? 'play' : 'pause'} className="h-3.5 w-3.5" />
              {safetyBusy === 'pause'
                ? 'Pausing…'
                : safetyBusy === 'resume'
                  ? 'Resuming…'
                  : isObserveOnly
                    ? 'Resume'
                    : 'Pause'}
            </button>
            <button
              type="button"
              disabled={safetyBusy !== null || agentDown || isPanic}
              onClick={() => void handlePanicSafeMode()}
              title="Cancel active tasks and lock into observe-only safe mode"
              className="btn-danger"
            >
              <Icon name="alert" className="h-3.5 w-3.5" />
              {safetyBusy === 'panic' ? 'Engaging…' : isPanic ? 'Panic mode' : 'Panic'}
            </button>
            </>
            )}
          </div>
        </header>

        {/* Banners, in order of severity. Each is a thin rule, not a card. */}
        {!api.isDesktop && !window.MeshAndroid && (
          <Notice tone="neutral">
            Browser preview. The agent control API and the settings file are only reachable
            from the desktop window.
          </Notice>
        )}
        {agentDown && <Notice tone="warn" mono>{AGENT_DOWN_LINE}</Notice>}
        {!agentDown && agentRejected && (
          <Notice tone="warn">
            The agent rejected the control token in {identity.data?.identity_path ?? 'identity.json'}.
          </Notice>
        )}
        {!agentDown && !agentRejected && api.isDesktop && agent.error && (
          <Notice tone="warn">The agent control API answered with an error: {agent.error.message}</Notice>
        )}
        {coordinatorDown && (
          <Notice tone="neutral">
            The coordinator is unreachable. Views show the last successful snapshot, if any.
          </Notice>
        )}
        {!coordinatorDown && coordinatorRejected && (
          <Notice tone="neutral">
            The coordinator rejected the session token. Set MESH_DASHBOARD_SESSION or write
            session.token in the shell data directory.
          </Notice>
        )}
        {isObserveOnly && !agentDown && (
          <Notice
            tone="warn"
            action={
              <button
                type="button"
                disabled={safetyBusy !== null}
                onClick={() => void handleTogglePause()}
                className="btn-secondary btn-sm"
              >
                Resume
              </button>
            }
          >
            <strong>{isPanic ? 'Panic safe mode' : 'Mesh paused'}</strong>
            {' — '}
            {currentSafety?.reason || 'Offloading is disabled; tasks stay local.'}
          </Notice>
        )}
        {safetyError && (
          <Notice
            tone="bad"
            action={
              <button type="button" onClick={() => setSafetyError(null)} className="btn-quiet btn-sm">
                Dismiss
              </button>
            }
          >
            Safety control failed: {safetyError}
          </Notice>
        )}
        {streamAlert && location.pathname !== '/stream' && (
          <Notice
            tone="neutral"
            action={
              <div className="flex shrink-0 items-center gap-1.5">
                <button
                  type="button"
                  onClick={() => {
                    if (
                      streamAlert.live &&
                      streamAlert.gameId &&
                      window.MeshAndroid?.openGamePlayer
                    ) {
                      const nodeId = localStorage.getItem('mesh_node_id') || ''
                      window.MeshAndroid.openGamePlayer(
                        getBrowserCoordinator(),
                        streamAlert.gameId,
                        streamAlert.gameName || 'Game',
                        nodeId,
                        'shooter',
                      )
                    } else {
                      navigate('/stream')
                    }
                  }}
                  className="btn-primary btn-sm"
                >
                  {streamAlert.live ? 'Play Now' : 'Open Stream'}
                </button>
                <button
                  type="button"
                  onClick={() => setStreamAlert(null)}
                  className="btn-quiet btn-sm"
                >
                  Dismiss
                </button>
              </div>
            }
          >
            <strong style={{ color: streamAlert.live ? 'var(--ok)' : 'var(--accent-ink)' }}>
              {streamAlert.live ? 'Live Stream' : 'Game Ready'}
            </strong>
            {' — '}
            {streamAlert.title}
          </Notice>
        )}

        <main ref={scroller} className="min-h-0 flex-1 overflow-y-auto overflow-x-hidden px-4 py-4 pb-20 md:px-6 md:py-5">
          <Routes>
            <Route path="/" element={<OverviewView nodeId={agentNodeId} isAdmin={isAdmin} />} />
            <Route path="/overview" element={<OverviewView nodeId={agentNodeId} isAdmin={isAdmin} />} />
            <Route path="/tasks" element={<TasksView nodeId={agentNodeId} isAdmin={isAdmin} />} />
            <Route path="/stream" element={<StreamView isAdmin={isAdmin} />} />
            <Route path="/nodes" element={<NodesView nodeId={agentNodeId} />} />
            <Route
              path="/settings"
              element={
                !api.isDesktop ? (
                  <Navigate to="/" replace />
                ) : (
                <SettingsView
                  nodeId={agentNodeId}
                  isAdmin={isAdmin}
                  onSaved={afterSettingsSaved}
                  onResetNetwork={handleLeaveRoom}
                />
                )
              }
            />
            <Route path="*" element={<Navigate to="/" replace />} />
          </Routes>
        </main>
      </div>

      {/* Phone navigation. The sidebar is hidden below md, so the same
          destinations live here as icons, plus the one action a phone user
          needs at hand: leaving the room. */}
      <nav
        className="fixed inset-x-0 bottom-0 z-20 flex border-t pb-[env(safe-area-inset-bottom)] md:hidden"
        style={{ background: 'var(--surface)', borderColor: 'var(--line)' }}
      >
        {navItems.map((item) => {
          const showStreamBadge = item.to === '/stream' && (streamIsLive || streamGameCount > 0)
          return (
            <NavLink
              key={item.to}
              to={item.to}
              end={item.end}
              className="relative flex flex-1 flex-col items-center gap-1 py-2 text-[10px] font-medium"
              style={({ isActive }) => ({
                color: isActive ? 'var(--accent-ink)' : 'var(--ink-3)',
                background: isActive ? 'var(--accent-wash)' : 'transparent',
              })}
            >
              <span className="relative">
                <Icon name={item.icon} className="h-5 w-5" />
                {showStreamBadge && (
                  <span
                    className="absolute -right-2.5 -top-1 flex h-4 min-w-[16px] items-center justify-center rounded-full px-1 text-[8.5px] font-bold leading-none text-white"
                    style={{ background: streamIsLive ? 'var(--ok)' : '#ef4444' }}
                  >
                    {streamIsLive ? '●' : streamGameCount}
                  </span>
                )}
              </span>
              {item.label}
            </NavLink>
          )
        })}
        <button
          type="button"
          onClick={() => void handleLeaveRoom()}
          className="flex flex-1 flex-col items-center gap-1 py-2 text-[10px] font-medium"
          style={{ color: 'var(--ink-3)' }}
        >
          <Icon name="logout" className="h-5 w-5" />
          Quit
        </button>
      </nav>
    </div>
  )
}

function Notice({
  children,
  tone,
  mono = false,
  action,
}: {
  children: React.ReactNode
  tone: 'neutral' | 'warn' | 'bad'
  mono?: boolean
  action?: React.ReactNode
}) {
  const palette =
    tone === 'warn'
      ? { bg: 'var(--warn-wash)', fg: 'var(--warn)', bd: 'var(--warn-line)' }
      : tone === 'bad'
        ? { bg: 'var(--bad-wash)', fg: 'var(--bad)', bd: 'var(--bad-line)' }
        : { bg: 'var(--surface-sunken)', fg: 'var(--ink-2)', bd: 'var(--line)' }
  return (
    <div
      className={`flex shrink-0 items-center justify-between gap-3 border-b px-5 py-1.5 text-[11.5px] ${mono ? 'mono' : ''}`}
      style={{ background: palette.bg, color: palette.fg, borderColor: palette.bd }}
    >
      <span className="min-w-0">{children}</span>
      {action}
    </div>
  )
}

/**
 * Shown for at most 1.2 s on first paint. It reports which two local services
 * have answered instead of pretending to compute a percentage.
 */
function BootScreen({ agentReady, coordinatorReady }: { agentReady: boolean; coordinatorReady: boolean }) {
  return (
    <div
      className="fixed inset-0 z-50 flex flex-col items-center justify-center"
      style={{ background: 'var(--canvas)' }}
    >
      <Logo className="h-10 w-10" />
      <p className="mt-3 text-[14px] font-semibold tracking-tight">Mesh-Compute</p>
      <div className="mt-4 w-[220px] space-y-1.5 text-[11px]" style={{ color: 'var(--ink-3)' }}>
        <BootRow ok={coordinatorReady} label="Coordinator" />
        <BootRow ok={agentReady} label="Local agent" />
      </div>
    </div>
  )
}

function BootRow({ ok, label }: { ok: boolean; label: string }) {
  return (
    <div className="flex items-center justify-between">
      <span>{label}</span>
      <span className="flex items-center gap-1.5">
        <StatusDot state={ok ? 'ok' : 'idle'} />
        {ok ? 'ready' : 'starting'}
      </span>
    </div>
  )
}
