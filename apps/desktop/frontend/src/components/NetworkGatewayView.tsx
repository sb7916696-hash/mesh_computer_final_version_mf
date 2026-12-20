import { useCallback, useEffect, useState } from 'react'
import {
  api,
  getMobileAgentStatus,
  isUnreachable,
  parseJoinInvite,
  withTimeout,
  type DiscoveredRoom,
} from '../services/api'
import { useApi } from '../hooks/useApi'
import { Badge, ErrorNote, Icon, Logo, ScopeLabel, StatusDot } from './ui'

// ---------------------------------------------------------------------------
// First run. One screen, one decision: host a room here, or join one that
// already exists.
//
// The screen is a fixed frame, not a dashboard: a dark rail that explains the
// product, and one card that holds the choice. Nothing on it moves because of
// polling, so the page cannot reflow while someone is typing a join code.
//
// Creating a room also chooses who may send work: MULTIPLE (everyone) or
// SINGLE (only the host, while joined devices process and return). The daemon
// enforces that, not this form.
// ---------------------------------------------------------------------------

interface NetworkGatewayProps {
  onJoined: () => void
  nodeId: string | null
  notice?: string | null
  onClearNotice?: () => void
}

export default function NetworkGatewayView({
  onJoined,
  nodeId,
  notice,
  onClearNotice,
}: NetworkGatewayProps) {
  const statusFetcher = useCallback(() => api.agentStatus(), [])
  const clusterFetcher = useCallback(() => api.coordinatorCluster(), [])

  const agent = useApi(statusFetcher, 3000)
  const cluster = useApi(clusterFetcher, 4000)

  const isMobileOrWeb = !api.isDesktop || /Android|iPhone|iPad/i.test(navigator.userAgent)

  const [activeTab, setActiveTab] = useState<'create' | 'join'>(() =>
    isMobileOrWeb ? 'join' : 'create',
  )

  // create
  const [roomName, setRoomName] = useState('Mesh-Cluster')
  // MULTIPLE: every device may send and run work. SINGLE: only this host may
  // send work; joined devices only process and return results. The daemon
  // enforces this, not the form.
  const [roomMode, setRoomMode] = useState<'MULTIPLE' | 'SINGLE'>('MULTIPLE')
  const [creating, setCreating] = useState(false)
  const [createError, setCreateError] = useState<string | null>(null)

  // join
  const [coordinatorIp, setCoordinatorIp] = useState('')
  const [joinCode, setJoinCode] = useState('')
  const [displayName, setDisplayName] = useState(() => {
    if (typeof window !== 'undefined' && window.MeshAndroid?.getDeviceModel) {
      try {
        const model = window.MeshAndroid.getDeviceModel()
        if (model && model.trim()) return model.trim()
      } catch {}
    }
    return isMobileOrWeb ? 'Android-Phone' : ''
  })
  const [nameEdited, setNameEdited] = useState(false)
  const [joining, setJoining] = useState(false)
  const [joinError, setJoinError] = useState<string | null>(null)
  const [scanning, setScanning] = useState(false)
  const [scanNotice, setScanNotice] = useState<string | null>(null)
  const [discoveredRooms, setDiscoveredRooms] = useState<DiscoveredRoom[]>([])
  const [showManualHost, setShowManualHost] = useState(false)
  const [consentModalMode, setConsentModalMode] = useState<'create' | 'join' | null>(null)
  const [consentTick, setConsentTick] = useState(0)
  // A host whose firewall blocks inbound traffic looks identical to a host that
  // is not running: discovery broadcasts leave, and nothing ever answers. Ask
  // Windows directly so the screen can say which one it is.
  const [firewallBlocked, setFirewallBlocked] = useState(false)
  // Which ports are uncovered. A bare boolean said "blocked" without saying
  // what to allow, which is not actionable on a machine where only the RPC
  // range is missing.
  const [firewallMissing, setFirewallMissing] = useState<string[]>([])
  const [firewallBusy, setFirewallBusy] = useState(false)
  const [firewallNote, setFirewallNote] = useState<string | null>(null)
  const [androidPerms, setAndroidPerms] = useState<{
    notificationsGranted: boolean
    batteryUnrestricted: boolean
  }>(() => {
    try {
      const raw = typeof window !== 'undefined' ? window.MeshAndroid?.getPermissionStatus?.() : undefined
      if (raw) return JSON.parse(raw) as { notificationsGranted: boolean; batteryUnrestricted: boolean }
    } catch {}
    return { notificationsGranted: true, batteryUnrestricted: true }
  })

  const refreshAndroidPermissions = useCallback(() => {
    try {
      const raw = typeof window !== 'undefined' ? window.MeshAndroid?.getPermissionStatus?.() : undefined
      if (raw) setAndroidPerms(JSON.parse(raw) as { notificationsGranted: boolean; batteryUnrestricted: boolean })
    } catch {}
  }, [])

  const deviceKey =
    displayName.trim() || agent.data?.display_name?.trim() || nodeId || 'local-device'

  const activeConsentKey =
    activeTab === 'create'
      ? `mesh_v2_consent:host:${(roomName.trim() || 'mesh-cluster').toLowerCase()}:${deviceKey.toLowerCase()}`
      : `mesh_v2_consent:join:${(coordinatorIp.trim() || joinCode.trim() || 'lan-auto').toLowerCase()}:${deviceKey.toLowerCase()}`

  const isConsentAccepted = (key: string): boolean => {
    void consentTick
    try {
      return Boolean(localStorage.getItem(key))
    } catch {
      return false
    }
  }

  // Fill the display name from what this device actually reports.
  useEffect(() => {
    if (nameEdited || displayName.trim()) return
    const realName =
      agent.data?.capabilities?.platform?.hostname?.trim() || agent.data?.display_name?.trim()
    if (realName) setDisplayName(realName)
  }, [agent.data, nameEdited, displayName])

  const refreshFirewall = useCallback(async () => {
    if (!api.isDesktop) return
    try {
      const status = await api.firewallStatus()
      setFirewallBlocked(!status.reachable)
      setFirewallMissing(status.missing ?? [])
    } catch {
      // an unreadable firewall is not evidence of a blocked one
    }
  }, [])

  // Check at start-up, not only when the join/create tab is opened: a machine
  // with incomplete rules is unreachable before the person gets that far.
  useEffect(() => {
    void refreshFirewall()
  }, [refreshFirewall])

  useEffect(() => {
    if (activeTab === 'join' || activeTab === 'create') void refreshFirewall()
  }, [activeTab, refreshFirewall])

  // The unprompted ask lives in App, which is always mounted: this screen is
  // only shown before a room is joined, so putting it here meant a device that
  // was already joined never re-checked. The banner and this button remain.

  async function allowFirewall() {
    setFirewallBusy(true)
    setFirewallNote('Waiting for Windows to confirm the permission prompt...')
    try {
      const result = await api.requestFirewallAccess()
      setFirewallBlocked(!result.reachable)
      // The call re-probes per port, so its own answer is the post-prompt state;
      // no second round trip that could disagree with what was just reported.
      setFirewallMissing(result.missing ?? [])
      setFirewallNote(
        result.declined
          ? 'The permission prompt was dismissed. Mesh-Compute cannot accept connections until Windows Firewall allows it.'
          : result.reachable
            ? 'Firewall updated. Other devices can reach this one now.'
            : 'The rules were not applied. Run the installer again and allow the Windows prompt.',
      )
    } catch (err) {
      setFirewallNote(err instanceof Error ? err.message : 'Could not change the firewall rules.')
    } finally {
      setFirewallBusy(false)
    }
  }

  const scanRooms = useCallback(async () => {
    setScanning(true)
    setJoinError(null)
    setScanNotice('Scanning this network for rooms…')

    try {
      const rooms = await api.discoverRooms()
      if (rooms.length > 0) {
        setDiscoveredRooms(rooms)
        if (rooms.length === 1) {
          setCoordinatorIp(rooms[0].endpoint.replace(/^https?:\/\//, ''))
          setScanNotice(`Found “${rooms[0].room_name}” at ${rooms[0].endpoint.replace(/^https?:\/\//, '')}`)
        } else {
          setScanNotice(`${rooms.length} rooms answered. Pick one below, or enter a code.`)
        }
        return
      }
      if (api.isDesktop) {
        setDiscoveredRooms([])
        setScanNotice('No room answered. Enter the 6-digit code, or set the host address by hand.')
        return
      }

      // Browser-only fallback (when running outside native APK / Tauri): probe common gateways.
      const candidates: string[] = []
      for (let i = 1; i <= 25; i++) {
        candidates.push(`192.168.43.${i}:8080`)
        candidates.push(`192.168.1.${i}:8080`)
        candidates.push(`192.168.0.${i}:8080`)
      }

      let foundHost: string | null = null
      const batchSize = 8
      for (let i = 0; i < candidates.length && !foundHost; i += batchSize) {
        const slice = candidates.slice(i, i + batchSize)
        const results = await Promise.all(
          slice.map(async (host) => {
            try {
              const controller = new AbortController()
              const timer = setTimeout(() => controller.abort(), 500)
              const res = await fetch(`http://${host}/health`, { signal: controller.signal })
              clearTimeout(timer)
              if (res.ok) return host
            } catch {}
            return null
          }),
        )
        foundHost = results.find((r) => r !== null) || null
      }

      if (foundHost) {
        setCoordinatorIp(foundHost)
        setScanNotice(`Found a host at ${foundHost}.`)
      } else {
        setScanNotice('No room answered on this Wi-Fi. Check the host firewall or tap Manual host.')
      }
    } catch {
      setScanNotice('Scan finished without a result. Enter the 6-digit code instead.')
    } finally {
      setScanning(false)
    }
  }, [])

  useEffect(() => {
    // A phone needs the scan most: it has no way to guess the host address.
    if (activeTab === 'join') void scanRooms()
  }, [activeTab, scanRooms])

  const coordinatorDown = isUnreachable(cluster.error)
  const agentDown = isUnreachable(agent.error)

  const isLocalhostOnMobile =
    isMobileOrWeb &&
    (coordinatorIp.includes('127.0.0.1') || coordinatorIp.toLowerCase().includes('localhost'))

  async function handlePastePayload() {
    try {
      const text = await navigator.clipboard.readText()
      if (!text) return
      try {
        const parsed = JSON.parse(text)
        if (parsed.host) setCoordinatorIp(String(parsed.host).replace(/^https?:\/\//, ''))
        if (parsed.code) setJoinCode(String(parsed.code))
        setScanNotice('Imported the host address and code from the clipboard.')
        return
      } catch {}

      const invited = parseJoinInvite(text)
      if (invited.code && invited.host) {
        setJoinCode(text.trim())
        setCoordinatorIp(invited.host)
        setScanNotice('Imported the host address and code from the clipboard.')
        return
      }
      const hostMatch = text.match(/(?:https?:\/\/)?([0-9a-zA-Z.:-]+:8080)/)
      if (hostMatch && hostMatch[1]) {
        setCoordinatorIp(hostMatch[1])
        setScanNotice(`Using host ${hostMatch[1]}.`)
      }
      const codeMatch = text.match(/(?:code=|#)([0-9]{6})/i)
      if (codeMatch && codeMatch[1]) setJoinCode(codeMatch[1])
    } catch {
      // clipboard denied; nothing to do
    }
  }

  async function executeCreateRoom() {
    if (!roomName.trim()) return
    setCreating(true)
    setCreateError(null)
    try {
      await api.createNetwork(roomName.trim(), roomMode)
      localStorage.setItem('mesh_network_joined', 'true')
      localStorage.setItem('mesh_network_role', 'ADMIN')
      localStorage.setItem('mesh_network_mode', roomMode)
      localStorage.setItem('mesh_room_name', roomName.trim())
      localStorage.setItem('mesh_coordinator_url', 'http://127.0.0.1:8080')
      onJoined()
    } catch (err) {
      setCreateError(err instanceof Error ? err.message : 'Could not create the room')
    } finally {
      setCreating(false)
    }
  }

  async function handleCreateRoom(e: React.FormEvent) {
    e.preventDefault()
    if (!roomName.trim()) return
    const key = `mesh_v2_consent:host:${roomName.trim().toLowerCase()}:${deviceKey.toLowerCase()}`
    if (!isConsentAccepted(key)) {
      setConsentModalMode('create')
      return
    }
    await executeCreateRoom()
  }

  async function executeJoinRoom() {
    // The host screen shows one string, `043369@192.168.1.20`, so a person can
    // pass along a single thing. Typing only the six digits still works and
    // falls back to discovery.
    const invite = parseJoinInvite(joinCode)
    const cleanCode = invite.code || joinCode.trim().replace(/\s+/g, '')
    if (!cleanCode || cleanCode.length !== 6) {
      setJoinError('Enter the 6-digit code, or paste the whole invite (for example 043369@192.168.1.20).')
      return
    }
    setJoining(true)
    setJoinError(null)

    try {
      const manualHost = (coordinatorIp.trim() || invite.host).trim()
      const normalizedHost = manualHost
        ? manualHost.startsWith('http')
          ? manualHost
          : `http://${manualHost}`
        : undefined

      if (!api.isDesktop && normalizedHost) {
        const current = await api.settings()
        if (current.coordinator_url !== normalizedHost) {
          await api.saveSettings({ ...current, coordinator_url: normalizedHost })
        }
      }

      const mobileStatus = !api.isDesktop ? getMobileAgentStatus() : null
      const resolvedName =
        displayName.trim() ||
        agent.data?.capabilities?.platform?.hostname?.trim() ||
        agent.data?.display_name?.trim() ||
        mobileStatus?.display_name ||
        'Worker-Node'

      const resp = await withTimeout(
        api.joinNetwork(
          cleanCode.toUpperCase(),
          resolvedName,
          normalizedHost,
          mobileStatus?.capabilities,
          mobileStatus?.node_id,
        ),
        45_000,
        normalizedHost
          ? `No answer from ${normalizedHost}. Check the host is running and that Windows Firewall on the host allows Mesh-Compute.`
          : 'Searching the network for the host timed out. Paste the full invite from the host (for example 043369@192.168.1.20) into the code box.',
      )

      const finalHost = resp.coordinator_url || normalizedHost || 'http://127.0.0.1:8080'
      localStorage.setItem('mesh_coordinator_url', finalHost)
      localStorage.setItem('mesh_network_joined', 'true')
      localStorage.setItem('mesh_network_role', 'WORKER')
      localStorage.setItem('mesh_room_name', resp.cluster?.room_name || 'Mesh Room')
      localStorage.setItem('mesh_display_name', resolvedName)

      onJoined()
    } catch (err) {
      setJoinError(
        err instanceof Error
          ? err.message
          : 'Could not join. Check that both devices are on the same network and the code has not expired.',
      )
      if (api.isDesktop) {
        // A failed join is the moment the firewall matters, so re-check and
        // offer the fix inline rather than leaving the user with an error.
        void refreshFirewall()
        setShowManualHost(true)
      }
    } finally {
      setJoining(false)
    }
  }

  async function handleJoinRoom(e: React.FormEvent) {
    e.preventDefault()
    const invite = parseJoinInvite(joinCode)
    const cleanCode = invite.code || joinCode.trim().replace(/\s+/g, '')
    if (!cleanCode || cleanCode.length !== 6) {
      setJoinError('Enter the 6-digit code, or paste the whole invite (for example 043369@192.168.1.20).')
      return
    }
    const scope = (coordinatorIp.trim() || invite.host || cleanCode).toLowerCase()
    const key = `mesh_v2_consent:join:${scope}:${deviceKey.toLowerCase()}`
    if (!isConsentAccepted(key)) {
      setConsentModalMode('join')
      return
    }
    await executeJoinRoom()
  }

  async function acceptConsentAndProceed() {
    const mode = consentModalMode
    if (!mode) return
    const key =
      mode === 'create'
        ? `mesh_v2_consent:host:${(roomName.trim() || 'mesh-cluster').toLowerCase()}:${deviceKey.toLowerCase()}`
        : `mesh_v2_consent:join:${(coordinatorIp.trim() || joinCode.trim() || 'lan-auto').toLowerCase()}:${deviceKey.toLowerCase()}`
    try {
      localStorage.setItem(
        key,
        JSON.stringify({
          accepted: true,
          version: 'v2',
          mode,
          device: deviceKey,
          accepted_at_ms: Date.now(),
        }),
      )
    } catch {
      // storage full or blocked; the consent simply will not persist
    }
    setConsentTick((n) => n + 1)
    setConsentModalMode(null)
    if (mode === 'create') {
      await executeCreateRoom()
    } else {
      await executeJoinRoom()
    }
  }

  return (
    <div
      className="relative flex min-h-full w-full flex-col justify-start px-3 py-4 sm:px-6 sm:py-8 md:items-center md:justify-center"
      style={{ background: 'var(--canvas)' }}
    >
      {/* A static backdrop. Nothing in here reacts to state, so the page never
          reflows underneath the form. */}
      <div
        aria-hidden="true"
        className="pointer-events-none absolute inset-0"
        style={{
          background:
            'radial-gradient(900px 420px at 50% -8%, var(--accent-wash) 0%, transparent 68%), radial-gradient(700px 500px at 100% 110%, var(--surface-sunken) 0%, transparent 70%)',
        }}
      />

      {/* The tablet: a fixed frame around two columns. The rail explains the
          product, the right column holds the single decision (host or join).
          Both columns keep a floor height so switching tabs cannot move the
          frame. */}
      <div
        className="relative mx-auto w-full max-w-[960px] rounded-2xl border md:overflow-hidden md:rounded-[26px]"
        style={{
          borderColor: 'var(--line)',
          background: 'var(--surface)',
          boxShadow: '0 1px 2px rgba(16,18,24,0.05), 0 30px 70px -28px rgba(16,18,24,0.35)',
        }}
      >
        <div className="grid min-h-0 grid-rows-[auto_1fr] md:min-h-[580px] md:grid-cols-[minmax(0,0.86fr)_minmax(0,1.14fr)] md:grid-rows-1">
          {/* --- Brand rail ------------------------------------------------ */}
          <aside
            className="relative flex flex-col justify-between gap-4 px-5 py-4 md:gap-8 md:px-7 md:py-8"
            style={{
              background: 'linear-gradient(168deg, #1b2432 0%, #131a26 58%, #0e141d 100%)',
              color: '#e8edf6',
            }}
          >
            <div>
              <div className="flex items-center gap-2.5">
                <span
                  className="flex h-9 w-9 items-center justify-center rounded-[10px]"
                  style={{ background: '#f4f6fa' }}
                >
                  <Logo className="h-6 w-6" />
                </span>
                <div>
                  <p className="text-[13.5px] font-semibold leading-none tracking-tight">
                    Mesh-Compute
                  </p>
                  <p
                    className="mt-1 text-[10px] uppercase tracking-[0.14em]"
                    style={{ color: '#8d9bb3' }}
                  >
                    Room gateway
                  </p>
                </div>
              </div>

              <h1 className="mt-7 hidden text-[22px] font-semibold leading-[1.25] tracking-tight md:block">
                One room.
                <br />
                Every machine.
              </h1>
              <p
                className="mt-2 hidden max-w-[300px] text-[11.5px] leading-relaxed md:block"
                style={{ color: '#a9b6cc' }}
              >
                Offload any task — a render, a fine-tune, a script — to whichever
                device in the room can actually run it.
              </p>

              <ul className="mt-6 hidden space-y-3 md:block">
                {[
                  ['01', 'Host or join', 'One 6-digit code. No accounts, no cloud.'],
                  ['02', 'Send the work', 'Whole tasks or split layers, chosen per job.'],
                  ['03', 'Keep the result', 'Output returns to the device that asked.'],
                ].map(([step, title, detail]) => (
                  <li key={step} className="flex gap-3">
                    <span className="mono mt-0.5 text-[10px]" style={{ color: '#6f7f99' }}>
                      {step}
                    </span>
                    <span className="min-w-0">
                      <span className="block text-[11.5px] font-medium" style={{ color: '#dbe3f0' }}>
                        {title}
                      </span>
                      <span className="block text-[10.5px] leading-snug" style={{ color: '#8695ad' }}>
                        {detail}
                      </span>
                    </span>
                  </li>
                ))}
              </ul>
            </div>

            <div
              className="flex flex-wrap items-center gap-x-4 gap-y-1.5 text-[10.5px]"
              style={{ color: '#93a2ba' }}
            >
              <span className="flex items-center gap-1.5">
                <StatusDot state={agentDown ? 'bad' : agent.data ? 'ok' : 'idle'} />
                {agentDown ? 'Agent not running' : agent.data ? 'Agent ready' : 'Agent starting'}
              </span>
              <span className="flex items-center gap-1.5">
                <StatusDot state={api.isDesktop ? (coordinatorDown ? 'bad' : cluster.data ? 'ok' : 'idle') : 'ok'} />
                {api.isDesktop
                  ? coordinatorDown
                    ? 'Coordinator not running'
                    : cluster.data
                      ? 'Coordinator ready'
                      : 'Coordinator starting'
                  : 'Mobile node ready'}
              </span>
            </div>
          </aside>

          {/* --- Decision --------------------------------------------------- */}
          <section className="flex min-h-0 flex-col gap-3 px-4 py-4 sm:px-6 sm:py-6">

        {notice && (
          <div
            className="mb-3 flex items-start justify-between gap-3 rounded-md border px-3 py-2 text-[11.5px]"
            style={{ borderColor: 'var(--warn-line)', background: 'var(--warn-wash)', color: 'var(--warn)' }}
          >
            <span className="min-w-0">{notice}</span>
            {onClearNotice && (
              <button type="button" onClick={onClearNotice} className="btn-quiet btn-sm -my-0.5 shrink-0">
                Dismiss
              </button>
            )}
          </div>
        )}

        {/* The decision card. Not a `Panel`: it lives inside the tablet frame
            and a second raised card inside it looked doubled. */}
        <div
          className="flex min-h-0 flex-1 flex-col rounded-lg border"
          style={{ borderColor: 'var(--line)' }}
        >
          <div
            className="grid grid-cols-2 gap-1 border-b p-1.5"
            style={{ borderColor: 'var(--line)', background: 'var(--surface-sunken)' }}
          >
            <TabButton active={activeTab === 'create'} onClick={() => setActiveTab('create')}>
              Host a room
            </TabButton>
            <TabButton
              active={activeTab === 'join'}
              onClick={() => {
                setActiveTab('join')
                setCreateError(null)
              }}
            >
              Join a room
            </TabButton>
          </div>

          {activeTab === 'create' ? (
            <form onSubmit={handleCreateRoom} className="space-y-4 px-4 py-4">
              <div>
                <p className="text-[13px] font-medium" style={{ color: 'var(--ink)' }}>
                  This device will coordinate the room.
                </p>
                <p className="mt-0.5 text-[11.5px] leading-relaxed" style={{ color: 'var(--ink-3)' }}>
                  Other devices join with a 6-digit code. Work is placed on whichever device has
                  the headroom to run it, and results come back to the device that submitted it.
                </p>
              </div>

              {createError && <ErrorNote message={createError} />}

              <label className="block">
                <span className="label">Room name</span>
                <input
                  type="text"
                  value={roomName}
                  onChange={(e) => setRoomName(e.target.value)}
                  placeholder="Mesh-Cluster"
                  className="input mt-1"
                  required
                />
                <span className="mt-1 block text-[10.5px]" style={{ color: 'var(--ink-3)' }}>
                  Visible to every device that joins.
                </span>
              </label>

              <div>
                <span className="label">Who can send work</span>
                <div className="mt-1 grid gap-2 sm:grid-cols-2" role="radiogroup" aria-label="Room mode">
                  {(
                    [
                      ['MULTIPLE', 'Multiple', 'Every device can send work and run work.'],
                      ['SINGLE', 'Single', 'Only this device sends; others only process.'],
                    ] as const
                  ).map(([value, title, detail]) => {
                    const active = roomMode === value
                    return (
                      <button
                        key={value}
                        type="button"
                        role="radio"
                        aria-checked={active}
                        onClick={() => setRoomMode(value)}
                        className="rounded-md border px-3 py-2 text-left transition-colors"
                        style={
                          active
                            ? { borderColor: 'var(--accent)', background: 'var(--accent-wash)' }
                            : { borderColor: 'var(--line)' }
                        }
                      >
                        <span className="flex items-center gap-1.5">
                          <span
                            className="flex h-3 w-3 items-center justify-center rounded-full border"
                            style={{
                              borderColor: active ? 'var(--accent)' : 'var(--line-strong)',
                              background: 'var(--surface)',
                            }}
                          >
                            {active && (
                              <span
                                className="h-1.5 w-1.5 rounded-full"
                                style={{ background: 'var(--accent)' }}
                              />
                            )}
                          </span>
                          <span className="text-[12px] font-medium" style={{ color: 'var(--ink)' }}>
                            {title}
                          </span>
                        </span>
                        <span
                          className="mt-1 block text-[10.5px] leading-snug"
                          style={{ color: 'var(--ink-3)' }}
                        >
                          {detail}
                        </span>
                      </button>
                    )
                  })}
                </div>
                <p className="mt-1.5 text-[10.5px]" style={{ color: 'var(--ink-3)' }}>
                  {roomMode === 'SINGLE'
                    ? 'Single mode: joined devices receive work and send results back, but cannot start their own tasks.'
                    : 'Multiple mode: the full mesh. Everyone sends work and everyone can be picked to run it.'}
                </p>
              </div>

              <div
                className="flex items-center justify-between gap-3 rounded-md border px-3 py-2"
                style={{ borderColor: 'var(--line)' }}
              >
                <span className="text-[11px] leading-snug" style={{ color: 'var(--ink-3)' }}>
                  Reads CPU, memory, GPU and battery state to decide what to keep local.
                </span>
                <button
                  type="button"
                  onClick={() => setConsentModalMode('create')}
                  className="btn-quiet btn-sm shrink-0"
                >
                  {isConsentAccepted(activeConsentKey) ? 'Consent saved' : 'What is observed'}
                </button>
              </div>

              <button type="submit" disabled={creating} className="btn-primary w-full">
                {creating ? 'Creating room…' : 'Create room'}
              </button>
            </form>
          ) : (
            <form onSubmit={handleJoinRoom} className="space-y-4 px-4 py-4">
              <div>
                <p className="text-[13px] font-medium" style={{ color: 'var(--ink)' }}>
                  Join a room that is already running.
                </p>
                <p className="mt-0.5 text-[11.5px] leading-relaxed" style={{ color: 'var(--ink-3)' }}>
                  Enter the 6-digit code from the host device. The host is found on this
                  Wi-Fi automatically, so the address is only needed if discovery is blocked.
                </p>
              </div>

              {joinError && <ErrorNote message={joinError} />}

              {scanNotice && (
                <div
                  className="flex items-start justify-between gap-3 rounded-md border px-3 py-2 text-[11.5px]"
                  style={{ borderColor: 'var(--accent-line)', background: 'var(--accent-wash)', color: 'var(--accent-ink)' }}
                >
                  <span className="min-w-0">{scanNotice}</span>
                  <button
                    type="button"
                    onClick={() => setScanNotice(null)}
                    className="shrink-0 text-[11px] font-semibold"
                    title="Dismiss"
                  >
                    ✕
                  </button>
                </div>
              )}

              <label className="block">
                <span className="label">6-digit join code or invite</span>
                <input
                  type="text"
                  value={joinCode}
                  onChange={(e) => setJoinCode(e.target.value)}
                  placeholder="000000"
                  // Long enough for a pasted invite (`123456@192.168.1.20`).
                  // Capping this at 6 silently truncated the invite the label
                  // promises, so pasting one produced a code with no host.
                  maxLength={64}
                  inputMode="numeric"
                  className={
                    joinCode.includes('@')
                      ? 'input mono mt-1 h-10 text-[13px]'
                      : 'input mono mt-1 h-10 text-center text-[18px] font-bold tracking-[0.32em]'
                  }
                  required
                />
                <span className="mt-1 block text-[10.5px]" style={{ color: 'var(--ink-3)' }}>
                  Shown on the host device’s Overview screen. The host address is found for you.
                </span>
              </label>

              <div className="flex gap-2">
                <button
                  type="button"
                  disabled={scanning}
                  onClick={() => void scanRooms()}
                  className="btn-secondary flex-1"
                >
                  <Icon name="refresh" className="h-3.5 w-3.5" />
                  {scanning ? 'Scanning…' : 'Scan network'}
                </button>
                <button type="button" onClick={() => void handlePastePayload()} className="btn-secondary">
                  <Icon name="copy" className="h-3.5 w-3.5" />
                  Paste
                </button>
              </div>

              {discoveredRooms.length > 0 && (
                <div>
                  <ScopeLabel>Rooms found</ScopeLabel>
                  <div className="mt-1 max-h-36 space-y-1 overflow-y-auto">
                    {discoveredRooms.map((room) => {
                      const cleanHost = room.endpoint.replace(/^https?:\/\//, '')
                      const selected = coordinatorIp === cleanHost
                      return (
                        <button
                          key={room.cluster_id}
                          type="button"
                          onClick={() => {
                            setCoordinatorIp(cleanHost)
                            setScanNotice(`Selected “${room.room_name}”.`)
                          }}
                          className="flex w-full items-center justify-between gap-2 rounded-md border px-2.5 py-1.5 text-left"
                          style={
                            selected
                              ? { borderColor: 'var(--accent)', background: 'var(--accent-wash)' }
                              : { borderColor: 'var(--line)' }
                          }
                        >
                          <span className="min-w-0">
                            <span className="block truncate text-[12px] font-medium" style={{ color: 'var(--ink)' }}>
                              {room.room_name}
                            </span>
                            <span className="mono block truncate text-[10.5px]" style={{ color: 'var(--ink-3)' }}>
                              {cleanHost}
                            </span>
                          </span>
                          <Badge tone="ok" dot>
                            {room.online_nodes} online
                          </Badge>
                        </button>
                      )
                    })}
                  </div>
                </div>
              )}

              {!api.isDesktop && window.MeshAndroid && (!androidPerms.notificationsGranted || !androidPerms.batteryUnrestricted) && (
                <div
                  className="rounded-md border px-3 py-2.5 text-[11px] leading-relaxed"
                  style={{ borderColor: 'var(--warn-line)', background: 'var(--warn-wash)', color: 'var(--warn)' }}
                >
                  <p className="font-semibold">Allow background & notification permissions</p>
                  <p className="mt-1">
                    {!androidPerms.batteryUnrestricted && 'Allow unrestricted background battery so Android keeps tasks alive with screen off. '}
                    {!androidPerms.notificationsGranted && 'Allow notifications so live game streams alert you right away.'}
                  </p>
                  <button
                    type="button"
                    onClick={() => {
                      window.MeshAndroid?.requestAllPermissions?.()
                      setTimeout(refreshAndroidPermissions, 1200)
                    }}
                    className="btn-secondary btn-sm mt-2"
                  >
                    Allow all permissions
                  </button>
                </div>
              )}

              {firewallBlocked && (
                <div
                  className="rounded-md border px-3 py-2.5 text-[11px] leading-relaxed"
                  style={{ borderColor: 'var(--warn-line)', background: 'var(--warn-wash)', color: 'var(--warn)' }}
                >
                  <p className="font-semibold">Windows Firewall is blocking inbound connections.</p>
                  <p className="mt-1">
                    Joining a room still works. Hosting one does not: no other device can
                    reach this machine until Mesh-Compute is allowed. Windows asks once.
                  </p>
                  {firewallMissing.length > 0 && (
                    <p className="mono mt-1 truncate" title={firewallMissing.join(', ')}>
                      Not allowed yet: {firewallMissing.join(', ')}
                    </p>
                  )}
                  <button
                    type="button"
                    onClick={() => void allowFirewall()}
                    disabled={firewallBusy}
                    className="btn-secondary btn-sm mt-2"
                  >
                    {firewallBusy ? 'Waiting for Windows...' : 'Allow through Windows Firewall'}
                  </button>
                  {firewallNote && <p className="mt-1.5">{firewallNote}</p>}
                </div>
              )}

              {isLocalhostOnMobile && (
                <div
                  className="rounded-md border px-3 py-2 text-[11px] leading-relaxed"
                  style={{ borderColor: 'var(--warn-line)', background: 'var(--warn-wash)', color: 'var(--warn)' }}
                >
                  <strong>127.0.0.1</strong> is this phone. Enter the host computer’s address instead,
                  for example <span className="mono">192.168.1.20:8080</span>.
                </div>
              )}

              <label className="block">
                <span className="label">This device’s name</span>
                <input
                  type="text"
                  value={displayName}
                  onChange={(e) => {
                    setNameEdited(true)
                    setDisplayName(e.target.value)
                  }}
                  placeholder="Studio-Laptop"
                  className="input mt-1"
                />
              </label>

              {!showManualHost && !coordinatorIp ? (
                <button
                  type="button"
                  onClick={() => setShowManualHost(true)}
                  className="btn-quiet btn-sm -mt-1 px-0"
                >
                  Set the host address by hand
                </button>
              ) : (
                <label className="block">
                  <span className="label">
                    Host address (optional)
                  </span>
                  <div className="mt-1 flex gap-2">
                    <input
                      type="text"
                      value={coordinatorIp}
                      onChange={(e) => setCoordinatorIp(e.target.value)}
                      placeholder="192.168.1.20:8080"
                      className="input mono"
                    />
                    {coordinatorIp && (
                      <button
                        type="button"
                        onClick={() => setCoordinatorIp('')}
                        className="btn-secondary btn-sm shrink-0"
                      >
                        Clear
                      </button>
                    )}
                  </div>
                </label>
              )}

              <div
                className="flex items-center justify-between gap-3 rounded-md border px-3 py-2"
                style={{ borderColor: 'var(--line)' }}
              >
                <span className="text-[11px] leading-snug" style={{ color: 'var(--ink-3)' }}>
                  Remote tasks run in a temporary folder here, under your own account.
                </span>
                <button
                  type="button"
                  onClick={() => setConsentModalMode('join')}
                  className="btn-quiet btn-sm shrink-0"
                >
                  {isConsentAccepted(activeConsentKey) ? 'Consent saved' : 'What is observed'}
                </button>
              </div>

              <button type="submit" disabled={joining} className="btn-primary w-full">
                {joining ? 'Joining…' : 'Join room'}
              </button>
            </form>
          )}
        </div>

          <div
            className="mt-auto flex flex-wrap items-center gap-x-3 gap-y-1 px-1 pt-1 text-[10.5px]"
            style={{ color: 'var(--ink-4)' }}
          >
            <span className="mono">
              {api.isDesktop && agent.data
                ? `127.0.0.1:${agent.data.control_port ?? 9797}`
                : 'LAN mode'}
            </span>
            <span aria-hidden="true">·</span>
            <span>Nothing leaves your local network.</span>
          </div>
          </section>
        </div>
      </div>

      {/* --- Consent --------------------------------------------------- */}
      {consentModalMode && (
        <div
          className="fixed inset-0 z-50 flex items-center justify-center px-4 py-6"
          style={{ background: 'rgba(22, 24, 29, 0.42)' }}
          role="dialog"
          aria-modal="true"
          aria-labelledby="mesh-consent-title"
        >
          <div
            className="w-full max-w-[460px] rounded-lg border bg-white"
            style={{ borderColor: 'var(--line)', boxShadow: '0 12px 32px rgba(22,24,29,0.18)' }}
          >
            <div className="flex items-start justify-between gap-3 border-b px-4 py-3" style={{ borderColor: 'var(--line)' }}>
              <div>
                <ScopeLabel>Device consent</ScopeLabel>
                <h2 id="mesh-consent-title" className="mt-1 text-[13.5px] font-semibold" style={{ color: 'var(--ink)' }}>
                  {consentModalMode === 'create'
                    ? `Host “${roomName.trim() || 'Mesh-Cluster'}”`
                    : `Join as “${deviceKey}”`}
                </h2>
              </div>
              <button
                type="button"
                onClick={() => setConsentModalMode(null)}
                className="btn-quiet btn-sm -mr-1 shrink-0"
                aria-label="Close"
              >
                ✕
              </button>
            </div>

            <div className="space-y-2.5 px-4 py-3.5 text-[11.5px] leading-relaxed" style={{ color: 'var(--ink-2)' }}>
              <div>
                <p className="font-semibold" style={{ color: 'var(--ink)' }}>
                  1. What is observed
                </p>
                <p className="mt-0.5">
                  On a desktop, <span className="mono">mesh-agent</span> reads CPU, memory,
                  GPU/VRAM, disk, battery and thermal state to decide whether this device has room
                  to take work. A phone browser can only report its model, Android version, RAM and
                  battery level, so everything else is sent as unknown rather than guessed.
                </p>
              </div>
              <div>
                <p className="font-semibold" style={{ color: 'var(--ink)' }}>
                  2. What it does with that
                </p>
                <p className="mt-0.5">
                  It keeps your reserves free, runs what fits locally, and hands the rest to another
                  device in the room. Pause and Panic are always available in the top bar.
                </p>
              </div>
              <div
                className="rounded-md border px-3 py-2"
                style={{ borderColor: 'var(--ok-line)', background: 'var(--ok-wash)', color: 'var(--ok)' }}
              >
                <p className="font-semibold">3. What remote work can touch</p>
                <p className="mt-0.5">
                  Each job runs in its own temporary folder with a time limit and capped output, under
                  your Windows account. It is not sandboxed: this build does not restrict its files or
                  its network access. Only accept work from a host you trust.
                </p>
              </div>
            </div>

            <div className="flex items-center justify-end gap-2 border-t px-4 py-3" style={{ borderColor: 'var(--line)' }}>
              <button type="button" onClick={() => setConsentModalMode(null)} className="btn-secondary">
                Cancel
              </button>
              <button type="button" onClick={() => void acceptConsentAndProceed()} className="btn-primary">
                Accept &amp; continue
              </button>
            </div>
          </div>
        </div>
      )}
    </div>
  )
}

function TabButton({
  active,
  onClick,
  children,
}: {
  active: boolean
  onClick: () => void
  children: React.ReactNode
}) {
  return (
    <button
      type="button"
      onClick={onClick}
      className="rounded px-3 py-1.5 text-[12.5px] font-medium transition-colors"
      style={
        active
          ? { background: 'var(--surface)', color: 'var(--ink)', boxShadow: 'inset 0 0 0 1px var(--line-strong)' }
          : { color: 'var(--ink-3)' }
      }
    >
      {children}
    </button>
  )
}
