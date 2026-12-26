import AppsPanel from './AppsPanel'
import { useCallback, useEffect, useState } from 'react'
import {
  api,
  formatBytes,
  formatPercent,
  isUnreachable,
  shortId,
  type Settings,
  type SettingsView as SettingsViewPayload,
} from '../services/api'
import { useApi } from '../hooks/useApi'
import {
  Badge,
  Empty,
  ErrorNote,
  Icon,
  KeyValue,
  Loading,
  Panel,
  PanelHead,
  ScopeLabel,
  Unavailable,
} from './ui'

// ---------------------------------------------------------------------------
// Settings edits the shell's own settings.json. Values are passed to the Tauri
// command, persisted to disk, and mirrored to mesh-agent's admission policy via
// PUT /v1/policy, so what is saved here is what actually governs offload.
//
// A worker sees the same file but not the host-only controls: it cannot change
// the coordinator it reports to and it cannot reset the room. That split is
// enforced here in the UI and, for reset, in the daemon itself.
// ---------------------------------------------------------------------------

const CONFLICT_POLICIES = ['refuse', 'overwrite-if-unchanged', 'rename'] as const

interface FormState {
  coordinator_url: string
  agent_port: string
  data_dir: string
  conflict_policy: string
  notification_channel: string
  reserve_cpu_percent: number
  reserve_memory_bytes: number
  reserve_vram_bytes: number
  accept_remote_work: boolean
  allow_on_battery: boolean
  max_concurrent_tasks: number
  display_name: string
  network_role: string
}

function formFrom(view: SettingsViewPayload): FormState {
  return {
    coordinator_url: view.coordinator_url,
    agent_port: String(view.agent_port),
    data_dir: view.data_dir,
    conflict_policy: view.conflict_policy,
    notification_channel: view.notification_channel,
    reserve_cpu_percent: view.reserve_cpu_percent ?? 25.0,
    reserve_memory_bytes: view.reserve_memory_bytes ?? 2 * 1024 * 1024 * 1024,
    reserve_vram_bytes: view.reserve_vram_bytes ?? 512 * 1024 * 1024,
    accept_remote_work: view.accept_remote_work ?? true,
    allow_on_battery: view.allow_on_battery ?? true,
    max_concurrent_tasks: view.max_concurrent_tasks ?? 4,
    display_name: view.display_name ?? '',
    network_role: view.network_role ?? 'STANDALONE',
  }
}

export default function SettingsView({
  nodeId,
  isAdmin: isAdminProp,
  onSaved,
  onResetNetwork,
}: {
  nodeId: string | null
  isAdmin?: boolean
  onSaved: (view: SettingsViewPayload) => void
  onResetNetwork?: () => void
}) {
  const settingsFetcher = useCallback(() => api.settings(), [])
  const settings = useApi(settingsFetcher, 0)

  const statusFetcher = useCallback(() => api.agentStatus(), [])
  const agentStatus = useApi(statusFetcher, 2000)

  const clusterFetcher = useCallback(() => api.coordinatorCluster(), [])
  const cluster = useApi(clusterFetcher, 4000)

  const sessionFetcher = useCallback(() => api.networkSession(), [])
  const session = useApi(sessionFetcher, 4000)

  const [form, setForm] = useState<FormState | null>(null)
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState<string | null>(null)
  const [notice, setNotice] = useState<string | null>(null)

  const [netBusy, setNetBusy] = useState(false)
  const [netNotice, setNetNotice] = useState<string | null>(null)
  const [netError, setNetError] = useState<string | null>(null)

  useEffect(() => {
    if (settings.data) setForm(formFrom(settings.data))
  }, [settings.data])

  function update<K extends keyof FormState>(key: K, value: FormState[K]) {
    setForm((current) => (current ? { ...current, [key]: value } : current))
    setNotice(null)
  }

  async function handleDisconnectNetwork() {
    setNetBusy(true)
    setNetError(null)
    setNetNotice(null)
    try {
      await api.leaveNetwork()
      setNetNotice('Left the room. This device is back in standalone mode.')
      localStorage.removeItem('mesh_network_joined')
      localStorage.removeItem('mesh_network_role')
      localStorage.removeItem('mesh_room_name')
      cluster.refetch()
      session.refetch()
      settings.refetch()
      onResetNetwork?.()
    } catch (err) {
      setNetError(err instanceof Error ? err.message : 'Could not leave the room')
    } finally {
      setNetBusy(false)
    }
  }

  async function handleDeleteNetworkConfig() {
    if (
      typeof window !== 'undefined' &&
      !window.confirm(
        'Delete this room? Every paired device is disconnected and the room returns to standalone. This cannot be undone.',
      )
    ) {
      return
    }
    setNetBusy(true)
    setNetError(null)
    setNetNotice(null)
    try {
      await api.resetNetwork()
      setNetNotice('Room deleted. All paired nodes were disconnected.')
      localStorage.removeItem('mesh_network_joined')
      localStorage.removeItem('mesh_room_name')
      cluster.refetch()
      session.refetch()
      settings.refetch()
      onResetNetwork?.()
    } catch (err) {
      setNetError(err instanceof Error ? err.message : 'Could not reset the room')
    } finally {
      setNetBusy(false)
    }
  }

  async function handleReconnectNetwork() {
    setNetBusy(true)
    setNetError(null)
    setNetNotice(null)
    try {
      await api.coordinatorCluster()
      cluster.refetch()
      session.refetch()
      agentStatus.refetch()
      setNetNotice('Handshake re-established with the coordinator.')
    } catch {
      setNetError(
        `Reconnect failed: no coordinator answered on ${form?.coordinator_url || 'the configured URL'}.`,
      )
    } finally {
      setNetBusy(false)
    }
  }

  async function submit(event: React.FormEvent) {
    event.preventDefault()
    if (!form) return
    const port = Number(form.agent_port)
    if (!Number.isInteger(port) || port < 1 || port > 65535) {
      setError('The agent control port must be a whole number between 1 and 65535.')
      return
    }
    const cpuVal = Number(form.reserve_cpu_percent)
    if (!Number.isFinite(cpuVal) || cpuVal < 0 || cpuVal > 100) {
      setError('CPU reserve percentage must be between 0 and 100.')
      return
    }
    const payload: Settings = {
      coordinator_url: form.coordinator_url,
      agent_port: port,
      data_dir: form.data_dir,
      conflict_policy: form.conflict_policy,
      notification_channel: form.notification_channel,
      reserve_cpu_percent: cpuVal,
      reserve_memory_bytes: Number(form.reserve_memory_bytes),
      reserve_vram_bytes: Number(form.reserve_vram_bytes),
      accept_remote_work: form.accept_remote_work,
      allow_on_battery: form.allow_on_battery,
      max_concurrent_tasks: Math.max(1, Math.min(16, Number(form.max_concurrent_tasks) || 1)),
      display_name: form.display_name,
      network_role: form.network_role,
    }
    setBusy(true)
    setError(null)
    setNotice(null)
    try {
      const next = await api.saveSettings(payload)
      setForm(formFrom(next))
      setNotice('Saved to settings.json and applied to mesh-agent policy.')
      onSaved(next)
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e))
    } finally {
      setBusy(false)
    }
  }

  const desktopUnavailable = isUnreachable(settings.error) && !api.isDesktop

  const capabilities = agentStatus.data?.capabilities
  const liveCpu = capabilities?.cpu
  const liveMemory = capabilities?.memory
  const liveGpu = capabilities?.gpus?.[0]

  const totalRam = liveMemory?.total_bytes ?? 16 * 1024 * 1024 * 1024
  const maxRamGiB = Math.max(32, Math.ceil(totalRam / (1024 * 1024 * 1024)))
  const totalVram = liveGpu?.total_vram_bytes ?? 8 * 1024 * 1024 * 1024
  const maxVramGiB = Math.max(16, Math.ceil(totalVram / (1024 * 1024 * 1024)))

  const currentCpuLoad = liveCpu?.utilization_percent ?? null
  const proposedCpuMaxLoad = form ? Math.max(0, Math.min(100, Math.round(100 - form.reserve_cpu_percent))) : 75
  const cpuConstrained = currentCpuLoad !== null && currentCpuLoad >= proposedCpuMaxLoad

  const currentMemAvailable = liveMemory?.available_bytes ?? null
  const proposedMemReserve = form?.reserve_memory_bytes ?? 2 * 1024 * 1024 * 1024
  const memConstrained =
    currentMemAvailable !== null && currentMemAvailable < proposedMemReserve

  const currentVramAvailable = liveGpu?.available_vram_bytes ?? null
  const proposedVramReserve = form?.reserve_vram_bytes ?? 512 * 1024 * 1024
  const vramConstrained =
    currentVramAvailable !== null && currentVramAvailable < proposedVramReserve

  const isWorker =
    isAdminProp === false ||
    form?.network_role === 'WORKER' ||
    localStorage.getItem('mesh_network_role') === 'WORKER'
  const isAdmin = !isWorker
  const roomName = session.data?.cluster?.room_name || cluster.data?.room_name || 'Mesh Room'

  return (
    <div className="space-y-4">
      {settings.error && (
        <ErrorNote
          message={
            desktopUnavailable
              ? 'settings.json is read by the desktop shell, so this form only works in the app window. A browser tab cannot read the file.'
              : settings.error.message
          }
        />
      )}
      {settings.loading && !settings.data ? (
        <Panel>
          <Loading label="Reading settings…" />
        </Panel>
      ) : !form ? (
        <Panel>
          <Empty
            title="Settings are not available"
            hint="The form is filled from settings.json by the desktop shell, so it stays empty in a plain browser."
          />
        </Panel>
      ) : (
        <form onSubmit={submit} className="space-y-4">
          {/* --- Room membership ------------------------------------------ */}
          <Panel>
            <PanelHead
              title={isAdmin ? 'Room' : 'Room connection'}
              detail={
                isAdmin
                  ? 'This device hosts the room. Workers join it with the code shown on Overview.'
                  : 'This device joined someone else’s room and reports tasks to their coordinator.'
              }
              action={
                <div className="flex items-center gap-1.5">
                  <Badge tone={isAdmin ? 'accent' : 'neutral'}>
                    {isAdmin ? 'host' : 'worker'}
                  </Badge>
                  <Badge tone={cluster.data ? 'ok' : 'neutral'} dot>
                    {cluster.data ? 'connected' : 'standalone'}
                  </Badge>
                </div>
              }
            />
            <div className="px-4 py-3">
              {netError && <ErrorNote message={netError} />}
              {netNotice && (
                <div
                  className="mb-3 rounded-md border px-3 py-2 text-[11.5px]"
                  style={{ borderColor: 'var(--ok-line)', background: 'var(--ok-wash)', color: 'var(--ok)' }}
                >
                  {netNotice}
                </div>
              )}

              <div className="grid gap-4 sm:grid-cols-2">
                <div>
                  <ScopeLabel>Room name</ScopeLabel>
                  <p className="mt-1 truncate text-[13px] font-semibold" style={{ color: 'var(--ink)' }}>
                    {roomName}
                  </p>
                  <p className="mt-0.5 text-[11px]" style={{ color: 'var(--ink-3)' }}>
                    {cluster.data ? `${cluster.data.online_nodes} of ${cluster.data.node_count} devices online` : 'no coordinator snapshot yet'}
                  </p>
                </div>
                <div>
                  <ScopeLabel>{isAdmin ? 'Coordinator endpoint' : 'Host coordinator'}</ScopeLabel>
                  <p className="mono mt-1 truncate text-[12px]" style={{ color: 'var(--ink)' }} title={form.coordinator_url}>
                    {form.coordinator_url.replace(/^https?:\/\//, '') || '—'}
                  </p>
                  <p className="mt-0.5 text-[11px]" style={{ color: 'var(--ink-3)' }}>
                    cluster {shortId(cluster.data?.cluster_id ?? '', 12) || '—'}
                  </p>
                </div>
              </div>

              <div className="mt-3.5 flex flex-wrap items-center gap-2 border-t pt-3" style={{ borderColor: 'var(--line)' }}>
                <button
                  type="button"
                  disabled={netBusy}
                  onClick={handleReconnectNetwork}
                  className="btn-secondary btn-sm"
                >
                  <Icon name="refresh" className="h-3.5 w-3.5" />
                  {netBusy ? 'Working…' : 'Reconnect'}
                </button>
                <button
                  type="button"
                  disabled={netBusy}
                  onClick={handleDisconnectNetwork}
                  className="btn-secondary btn-sm"
                >
                  {isAdmin ? 'Close room & go standalone' : 'Leave room'}
                </button>

                {/* Host-only and last on the row: it deletes every pairing. */}
                {isAdmin && (
                  <button
                    type="button"
                    disabled={netBusy}
                    onClick={handleDeleteNetworkConfig}
                    className="btn-danger btn-sm ml-auto"
                    title="Disconnect every paired device and reset this room"
                  >
                    Delete room & reset
                  </button>
                )}
              </div>
            </div>
          </Panel>

          {/* --- Participation -------------------------------------------- */}
          <Panel>
            <PanelHead
              title="Participation"
              detail="Whether this machine takes remote work from the room, and what it keeps back for itself."
              action={
                <Badge tone={form.accept_remote_work ? 'ok' : 'warn'} dot>
                  {form.accept_remote_work ? 'accepting remote work' : 'remote work off'}
                </Badge>
              }
            />
            <div className="grid gap-3 px-4 py-3.5 sm:grid-cols-3">
              <label
                className="flex cursor-pointer items-start gap-2.5 rounded-md border px-3 py-2.5"
                style={{ borderColor: 'var(--line)' }}
              >
                <input
                  type="checkbox"
                  checked={form.accept_remote_work}
                  onChange={(e) => update('accept_remote_work', e.target.checked)}
                  className="mt-0.5 h-3.5 w-3.5"
                  style={{ accentColor: 'var(--accent)' }}
                />
                <span>
                  <span className="block text-[12px] font-medium" style={{ color: 'var(--ink)' }}>
                    Accept remote tasks
                  </span>
                  <span className="mt-0.5 block text-[11px] leading-snug" style={{ color: 'var(--ink-3)' }}>
                    Let the coordinator place other devices’ work here.
                  </span>
                </span>
              </label>

              <label
                className="flex cursor-pointer items-start gap-2.5 rounded-md border px-3 py-2.5"
                style={{ borderColor: 'var(--line)' }}
              >
                <input
                  type="checkbox"
                  checked={form.allow_on_battery}
                  onChange={(e) => update('allow_on_battery', e.target.checked)}
                  className="mt-0.5 h-3.5 w-3.5"
                  style={{ accentColor: 'var(--accent)' }}
                />
                <span>
                  <span className="block text-[12px] font-medium" style={{ color: 'var(--ink)' }}>
                    Run on battery
                  </span>
                  <span className="mt-0.5 block text-[11px] leading-snug" style={{ color: 'var(--ink-3)' }}>
                    Keep working unplugged, subject to the battery floor.
                  </span>
                </span>
              </label>

              <div className="rounded-md border px-3 py-2.5" style={{ borderColor: 'var(--line)' }}>
                <span className="block text-[12px] font-medium" style={{ color: 'var(--ink)' }}>
                  Parallel slots
                </span>
                <div className="mt-1 flex items-center gap-2">
                  <input
                    type="number"
                    min={1}
                    max={16}
                    value={form.max_concurrent_tasks}
                    onChange={(e) =>
                      update(
                        'max_concurrent_tasks',
                        Math.max(1, Math.min(16, Number(e.target.value) || 1)),
                      )
                    }
                    className="input w-16 text-center"
                  />
                  <span className="text-[11px]" style={{ color: 'var(--ink-3)' }}>
                    tasks at once
                  </span>
                </div>
              </div>
            </div>
          </Panel>

          {/* --- Offload thresholds --------------------------------------- */}
          <Panel>
            <PanelHead
              title="Offload thresholds"
              detail="A task that would push this device past these limits is moved to another node instead of running here."
              action={
                <Badge tone={agentStatus.data ? 'ok' : 'neutral'} dot>
                  {agentStatus.data ? 'agent connected' : 'agent offline'}
                </Badge>
              }
            />
            <div className="space-y-5 px-4 py-4">
              <Threshold
                label="Auto-offload above CPU load"
                value={`${proposedCpuMaxLoad}%`}
                detail={`Triggers offloading above ${proposedCpuMaxLoad}% CPU (${form.reserve_cpu_percent}% kept reserved).`}
                live={
                  currentCpuLoad !== null
                    ? `now ${formatPercent(currentCpuLoad)}`
                    : 'no live CPU reading'
                }
                constrained={cpuConstrained}
                meterValue={currentCpuLoad ?? 0}
                markerPercent={proposedCpuMaxLoad}
                markerLabel={`offload above ${proposedCpuMaxLoad}%`}
                control={
                  <div className="flex items-center gap-3">
                    <input
                      type="range"
                      min="5"
                      max="100"
                      step="1"
                      value={proposedCpuMaxLoad}
                      onChange={(e) =>
                        update('reserve_cpu_percent', Math.max(0, Math.min(95, 100 - Number(e.target.value))))
                      }
                      className="h-1.5 w-full max-w-[220px] cursor-pointer"
                      style={{ accentColor: 'var(--accent)' }}
                    />
                    <input
                      type="number"
                      min="5"
                      max="100"
                      step="1"
                      value={proposedCpuMaxLoad}
                      onChange={(e) => {
                        const trigger = Math.max(5, Math.min(100, Number(e.target.value)))
                        update('reserve_cpu_percent', 100 - trigger)
                      }}
                      className="input w-16 text-center"
                    />
                  </div>
                }
              />

              <Threshold
                label="Memory reserve"
                value={formatBytes(form.reserve_memory_bytes)}
                detail="This much RAM must stay free; a task needing more headroom offloads."
                live={
                  currentMemAvailable !== null
                    ? `${formatBytes(currentMemAvailable)} free of ${formatBytes(totalRam)}`
                    : 'no live memory reading'
                }
                constrained={memConstrained}
                meterValue={
                  totalRam > 0 ? ((currentMemAvailable ?? 0) / totalRam) * 100 : 0
                }
                markerPercent={totalRam > 0 ? (form.reserve_memory_bytes / totalRam) * 100 : 0}
                markerLabel={`floor ${formatBytes(form.reserve_memory_bytes)}`}
                control={
                  <div className="flex items-center gap-3">
                    <input
                      type="range"
                      min={536870912}
                      max={String(maxRamGiB * 1024 * 1024 * 1024)}
                      step={268435456}
                      value={form.reserve_memory_bytes}
                      onChange={(e) => update('reserve_memory_bytes', Number(e.target.value))}
                      className="h-1.5 w-full max-w-[220px] cursor-pointer"
                      style={{ accentColor: 'var(--accent)' }}
                    />
                    <div className="flex items-center gap-1">
                      <input
                        type="number"
                        step="0.25"
                        min="0.5"
                        max={maxRamGiB}
                        value={(form.reserve_memory_bytes / (1024 * 1024 * 1024)).toFixed(2)}
                        onChange={(e) => {
                          const val = parseFloat(e.target.value)
                          if (!isNaN(val) && val >= 0) {
                            update('reserve_memory_bytes', Math.round(val * 1024 * 1024 * 1024))
                          }
                        }}
                        className="input w-16 text-center"
                      />
                      <span className="text-[11px]" style={{ color: 'var(--ink-3)' }}>
                        GiB
                      </span>
                    </div>
                  </div>
                }
              />

              <Threshold
                label="GPU / VRAM reserve"
                value={formatBytes(form.reserve_vram_bytes)}
                detail="VRAM kept free on the local GPU; GPU-bound work offloads when it does not fit."
                live={
                  liveGpu
                    ? currentVramAvailable !== null
                      ? `${formatBytes(currentVramAvailable)} free of ${formatBytes(totalVram)}`
                      : `${formatBytes(totalVram)} total`
                    : 'no GPU reported'
                }
                constrained={vramConstrained}
                meterValue={liveGpu && totalVram > 0 ? ((currentVramAvailable ?? 0) / totalVram) * 100 : 0}
                markerPercent={liveGpu && totalVram > 0 ? (form.reserve_vram_bytes / totalVram) * 100 : 0}
                markerLabel={`reserve ${formatBytes(form.reserve_vram_bytes)}`}
                control={
                  <div className="flex items-center gap-3">
                    <input
                      type="range"
                      min={0}
                      max={String(maxVramGiB * 1024 * 1024 * 1024)}
                      step={134217728}
                      value={form.reserve_vram_bytes}
                      onChange={(e) => update('reserve_vram_bytes', Number(e.target.value))}
                      className="h-1.5 w-full max-w-[220px] cursor-pointer"
                      style={{ accentColor: 'var(--accent)' }}
                    />
                    <div className="flex items-center gap-1">
                      <input
                        type="number"
                        step="0.25"
                        min="0"
                        max={maxVramGiB}
                        value={(form.reserve_vram_bytes / (1024 * 1024 * 1024)).toFixed(2)}
                        onChange={(e) => {
                          const val = parseFloat(e.target.value)
                          if (!isNaN(val) && val >= 0) {
                            update('reserve_vram_bytes', Math.round(val * 1024 * 1024 * 1024))
                          }
                        }}
                        className="input w-16 text-center"
                      />
                      <span className="text-[11px]" style={{ color: 'var(--ink-3)' }}>
                        GiB
                      </span>
                    </div>
                  </div>
                }
              />
            </div>
          </Panel>

          <AppsPanel />

          <div className="grid gap-4 lg:grid-cols-[1.05fr_1fr]">
            {/* --- Connection --------------------------------------------- */}
            <Panel>
              <PanelHead
                title="Connection"
                detail="Values read from settings.json on this machine."
                action={
                  <button
                    type="button"
                    onClick={() => settings.refetch()}
                    className="btn-quiet btn-sm"
                  >
                    <Icon name="refresh" className="h-3.5 w-3.5" />
                    Re-read
                  </button>
                }
              />
              <div className="space-y-3.5 px-4 py-3.5">
                <Field label="Device display name" hint="Shown to every node in the room.">
                  <input
                    value={form.display_name}
                    onChange={(e) => update('display_name', e.target.value)}
                    placeholder="Studio-Laptop"
                    spellCheck={false}
                    className="input"
                  />
                </Field>

                <Field
                  label={isAdmin ? 'Coordinator URL' : 'Host coordinator URL'}
                  hint={
                    isAdmin
                      ? 'A bare host is accepted; http:// is added when saved.'
                      : 'Set by room pairing. Use Leave room above to change hosts.'
                  }
                >
                  <input
                    value={form.coordinator_url}
                    onChange={(e) => update('coordinator_url', e.target.value)}
                    readOnly={!isAdmin}
                    placeholder="http://127.0.0.1:8080"
                    spellCheck={false}
                    className={`input mono ${!isAdmin ? 'cursor-not-allowed' : ''}`}
                    style={!isAdmin ? { background: 'var(--surface-sunken)', color: 'var(--ink-3)' } : undefined}
                  />
                </Field>

                <Field
                  label="Agent control port"
                  hint="Loopback port mesh-agent answers /v1/status on."
                >
                  <input
                    value={form.agent_port}
                    onChange={(e) => update('agent_port', e.target.value)}
                    inputMode="numeric"
                    className="input mono w-[150px]"
                  />
                </Field>

                <Field
                  label="Agent data directory"
                  hint="identity.json is read from here to authenticate loopback calls."
                >
                  <input
                    value={form.data_dir}
                    onChange={(e) => update('data_dir', e.target.value)}
                    placeholder="empty for MESH_AGENT_DATA_DIR or ~/.mesh"
                    spellCheck={false}
                    className="input mono"
                  />
                </Field>

                <div className="grid grid-cols-2 gap-3">
                  <Field label="Conflict policy">
                    <select
                      value={form.conflict_policy}
                      onChange={(e) => update('conflict_policy', e.target.value)}
                      className="input"
                    >
                      {CONFLICT_POLICIES.map((policy) => (
                        <option key={policy} value={policy}>
                          {policy}
                        </option>
                      ))}
                    </select>
                  </Field>
                  <Field label="Notification channel">
                    <input
                      value={form.notification_channel}
                      onChange={(e) => update('notification_channel', e.target.value)}
                      placeholder="desktop"
                      spellCheck={false}
                      className="input"
                    />
                  </Field>
                </div>

              </div>
            </Panel>

            {/* --- Resolved on this device -------------------------------- */}
            <Panel>
              <PanelHead
                title="Resolved on this device"
                detail="What the shell and agent actually read at run time."
              />
              {!settings.data ? (
                <Empty
                  title="Nothing to show"
                  hint="These paths come from the desktop shell's own resolution, not from the browser."
                />
              ) : (
                <div className="px-4 py-3">
                  <KeyValue label="Settings file" value={settings.data.settings_path} mono />
                  <KeyValue label="Agent data directory" value={settings.data.resolved_data_dir} mono />
                  <KeyValue
                    label="Identity file"
                    value={
                      settings.data.identity_present ? (
                        settings.data.identity_path
                      ) : (
                        <Unavailable reason="mesh-agent has not written identity.json here yet" />
                      )
                    }
                    mono
                  />
                  <KeyValue
                    label="Identity node"
                    value={
                      nodeId ? (
                        shortId(nodeId, 20)
                      ) : (
                        <Unavailable reason="identity.json has no node_id yet" />
                      )
                    }
                    mono
                  />
                  <KeyValue
                    label="Active CPU reserve"
                    value={`${settings.data.reserve_cpu_percent ?? 25.0}%`}
                  />
                  <KeyValue
                    label="Active memory floor"
                    value={formatBytes(settings.data.reserve_memory_bytes ?? 2 * 1024 * 1024 * 1024)}
                  />
                  <KeyValue
                    label="Active VRAM reserve"
                    value={formatBytes(settings.data.reserve_vram_bytes ?? 512 * 1024 * 1024)}
                  />
                  <KeyValue
                    label="Coordinator session token"
                    value={
                      settings.data.session_token_present ? (
                        <Badge tone="ok">present</Badge>
                      ) : (
                        <Badge tone="warn">absent</Badge>
                      )
                    }
                  />
                  <KeyValue label="Token source" value={settings.data.session_token_source || 'none'} />
                  <KeyValue
                    label="Agent port in use"
                    value={`127.0.0.1:${settings.data.agent_port}`}
                    mono
                  />
                </div>
              )}
            </Panel>
          </div>

          {/* Always in view, wherever the page is scrolled to. The page's own
              padding keeps it clear of a narrow window's navigation. */}
          <div
            className="panel sticky -bottom-3 z-10 flex items-center gap-3 px-4 py-2.5 md:-bottom-4"
            style={{ boxShadow: '0 -6px 20px -12px rgba(21, 26, 45, 0.35)' }}
          >
            <button type="submit" disabled={busy} className="btn-primary shrink-0">
              <Icon name="check" className="h-3.5 w-3.5" />
              {busy ? 'Saving…' : 'Save & apply'}
            </button>
            <span
              role="status"
              className="min-w-0 text-[11.5px]"
              style={{ color: error ? 'var(--bad)' : notice ? 'var(--ok)' : 'var(--ink-3)' }}
            >
              {error ?? notice ?? 'Changes apply to this laptop once you save.'}
            </span>
          </div>
        </form>
      )}
    </div>
  )
}

/** Label + control + hint, used for every settings input. */
function Field({
  label,
  hint,
  children,
}: {
  label: string
  hint?: string
  children: React.ReactNode
}) {
  return (
    <label className="block">
      <span className="label">{label}</span>
      <div className="mt-1">{children}</div>
      {hint && (
        <span className="mt-1 block text-[10.5px] leading-snug" style={{ color: 'var(--ink-3)' }}>
          {hint}
        </span>
      )}
    </label>
  )
}

/**
 * One threshold: the current setting, the live reading it is compared against,
 * and a bar with a marker at the threshold. The marker is what makes the number
 * meaningful — a bare percentage would not say what it is a percentage of.
 */
function Threshold({
  label,
  value,
  detail,
  live,
  constrained,
  meterValue,
  markerPercent,
  markerLabel,
  control,
}: {
  label: string
  value: string
  detail: string
  live: string
  constrained: boolean
  meterValue: number
  markerPercent: number
  markerLabel: string
  control: React.ReactNode
}) {
  const fill = Math.min(100, Math.max(0, meterValue))
  const marker = Math.min(100, Math.max(0, markerPercent))
  return (
    <div className="border-b pb-4 last:border-0 last:pb-0" style={{ borderColor: 'var(--line)' }}>
      <div className="flex flex-wrap items-baseline justify-between gap-2">
        <div className="flex items-baseline gap-2">
          <span className="text-[12.5px] font-medium" style={{ color: 'var(--ink)' }}>
            {label}
          </span>
          <span className="mono text-[12px]" style={{ color: 'var(--accent-ink)' }}>
            {value}
          </span>
        </div>
        <span className="flex items-center gap-1.5 text-[11px]" style={{ color: 'var(--ink-3)' }}>
          <Badge tone={constrained ? 'warn' : 'neutral'} dot>
            {constrained ? 'at limit' : 'headroom'}
          </Badge>
          {live}
        </span>
      </div>

      <p className="mt-1 text-[11px] leading-snug" style={{ color: 'var(--ink-3)' }}>
        {detail}
      </p>

      <div className="relative mt-2 h-[6px] w-full overflow-hidden rounded-full" style={{ background: 'var(--track)' }}>
        <div
          className="h-full rounded-full transition-[width] duration-300"
          style={{ width: `${fill}%`, background: constrained ? 'var(--warn)' : 'var(--accent)' }}
        />
        <div
          className="absolute top-0 h-full w-[2px]"
          style={{ left: `${marker}%`, background: 'var(--ink)' }}
          title={markerLabel}
        />
      </div>

      <div className="mt-2 flex flex-wrap items-center justify-between gap-3">
        {control}
        <span className="text-[10.5px]" style={{ color: 'var(--ink-4)' }}>
          {markerLabel}
        </span>
      </div>
    </div>
  )
}
