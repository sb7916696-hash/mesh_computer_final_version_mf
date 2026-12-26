import { useCallback, useEffect, useMemo, useState } from 'react'
import {
  api,
  formatBytes,
  formatDuration,
  formatPercent,
  formatRelative,
  isUnreachable,
  shortId,
  type AgentStatus,
  type AgentTask,
} from '../services/api'
import { useApi } from '../hooks/useApi'
import {
  Badge,
  Empty,
  ErrorNote,
  Figure,
  KeyValue,
  Loading,
  Meter,
  Panel,
  PanelHead,
  ScopeLabel,
  Unavailable,
  stateTone,
} from './ui'

// ---------------------------------------------------------------------------
// Overview answers three questions, in order, for the device you are sitting
// at:
//
//   1. Is this device healthy enough to take work?  (resources + policy)
//   2. What is it running right now?                (local + offloaded tasks)
//   3. How do I get another device into the room?   (join code, host address)
//
// There is no submit form: mesh-agent decides on its own whether a local task
// runs here or moves to the mesh.
// ---------------------------------------------------------------------------

const ACTIVE_STATES = new Set(['admitted', 'running'])

export default function OverviewView({
  nodeId,
  isAdmin: isAdminProp,
}: {
  nodeId: string | null
  isAdmin?: boolean
}) {
  const statusFetcher = useCallback(() => api.agentStatus(), [])
  const tasksFetcher = useCallback(() => api.agentTasks(), [])
  const coordinatorFetcher = useCallback(() => api.coordinatorTasks(nodeId), [nodeId])
  const sessionFetcher = useCallback(() => api.networkSession(), [])
  const hostIpFetcher = useCallback(() => api.hostIp(), [])
  const hostIpsFetcher = useCallback(() => api.hostIps(), [])

  const status = useApi(statusFetcher, 2000)
  const tasks = useApi(tasksFetcher, 2000)
  const coordinator = useApi(coordinatorFetcher, 5000)
  const session = useApi(sessionFetcher, 3000)
  const hostIp = useApi(hostIpFetcher, 10_000)
  const hostIps = useApi(hostIpsFetcher, 10_000)

  const [copyNotice, setCopyNotice] = useState<string | null>(null)
  const [cancelling, setCancelling] = useState<string | null>(null)
  const [cancelError, setCancelError] = useState<string | null>(null)

  const isAdmin = isAdminProp ?? session.data?.is_admin ?? false
  const device: AgentStatus | null = status.data
  const capabilities = device?.capabilities
  const cpu = capabilities?.cpu
  const memory = capabilities?.memory
  const gpu = capabilities?.gpus?.[0]
  const policy = device?.policy

  // The host console needs a live code; ask for one once if the session has none.
  useEffect(() => {
    if (isAdmin && session.data?.is_admin && !session.data.pairing_code) {
      api.pairing().then(() => session.refetch()).catch(() => {})
    }
  }, [isAdmin, session.data?.is_admin, session.data?.pairing_code, session])

  const activeLocal = useMemo(
    () => (tasks.data ?? []).filter((task) => ACTIVE_STATES.has(task.state.toUpperCase())),
    [tasks.data],
  )

  const recentLocal = useMemo(
    () =>
      [...(tasks.data ?? [])]
        .sort((a, b) => b.started_ms - a.started_ms)
        .slice(0, 6),
    [tasks.data],
  )

  const offloaded = useMemo(() => {
    if (!nodeId) return []
    return (coordinator.data ?? [])
      .filter(
        (task) =>
          task.origin_node_id === nodeId &&
          task.assigned_node_id !== null &&
          task.assigned_node_id !== nodeId,
      )
      .sort((a, b) => b.created_at_ms - a.created_at_ms)
      .slice(0, 6)
  }, [coordinator.data, nodeId])

  function copy(text: string, label: string) {
    navigator.clipboard.writeText(text).then(
      () => {
        setCopyNotice(`${label} copied`)
        setTimeout(() => setCopyNotice(null), 2200)
      },
      () => {},
    )
  }

  async function cancelLocal(task: AgentTask) {
    setCancelling(task.task_id)
    setCancelError(null)
    try {
      await api.agentCancel(task.task_id)
      tasks.refetch()
    } catch (e) {
      setCancelError(e instanceof Error ? e.message : String(e))
    } finally {
      setCancelling(null)
    }
  }

  const agentDown = isUnreachable(status.error)
  const unreported = 'mesh-agent has not answered yet'
  const roomSession = session.data
  const phoneHostIp =
    !api.isDesktop && window.MeshAndroid?.isPhoneCoordinatorRunning?.()
      ? window.MeshAndroid?.getLocalLanIp?.()
      : null
  const resolvedIp = phoneHostIp || hostIp.data
  const hostAddress = resolvedIp ? `${resolvedIp}:8080` : null
  const otherIps = (hostIps.data ?? []).filter((ip) => ip !== '127.0.0.1' && ip !== hostIp.data)

  const cpuLoad = cpu?.utilization_percent ?? null
  // The agent's own admission threshold: how much CPU it may use before offloading.
  const cpuCeiling = policy ? Math.max(0, 100 - policy.reserve_cpu_percent) : null
  const cpuConstrained = cpuLoad !== null && cpuCeiling !== null && cpuLoad >= cpuCeiling
  const memUsedPct =
    memory && memory.total_bytes > 0
      ? Math.round((memory.used_bytes / memory.total_bytes) * 100)
      : null

  const activeCount = device?.active_tasks ?? activeLocal.length

  return (
    <div className="space-y-4">
      {/* --- Row 1: the four numbers that describe this device -------------- */}
      <Panel>
        <div className="grid grid-cols-2 divide-x lg:grid-cols-4" style={{ borderColor: 'var(--line)' }}>
          <div style={{ borderColor: 'var(--line)' }}>
            <Figure
              label="Agent"
              value={agentDown ? 'Down' : device ? 'Up' : '—'}
              hint={
                agentDown
                  ? 'not running on this device'
                  : device
                    ? `control port ${device.control_port}`
                    : unreported
              }
            />
          </div>
          <div style={{ borderColor: 'var(--line)' }}>
            <Figure
              label="Running here"
              value={activeCount}
              hint={activeCount === 1 ? '1 task on this machine' : `${activeCount} tasks on this machine`}
            />
          </div>
          <div style={{ borderColor: 'var(--line)' }}>
            <Figure
              label="Running elsewhere"
              value={offloaded.filter((t) => !['completed', 'failed', 'cancelled'].includes(t.state.toLowerCase())).length}
              hint="this device's work on other devices"
            />
          </div>
          <div style={{ borderColor: 'var(--line)' }}>
            <Figure
              label="Accepting work"
              value={
                !device
                  ? '—'
                  : device.safety?.panic
                    ? 'No'
                    : device.accepting_work === false
                      ? 'No'
                      : device.accepting_work === true
                        ? 'Yes'
                        : '—'
              }
              hint={
                device?.worker_blocked_reason
                  ? device.worker_blocked_reason
                  : device?.safety?.panic
                    ? 'panic safe mode is engaged'
                    : device?.safety?.observe_only || device?.safety?.paused
                      ? 'paused: observe-only'
                      : 'ready to run work for other devices'
              }
            />
          </div>
        </div>
      </Panel>

      <div className="grid gap-4 lg:grid-cols-[1.15fr_1fr]">
        {/* --- Resources: three honest meters ------------------------------ */}
        <Panel>
          <PanelHead
            title="This device"
            detail={capabilities ? `${capabilities.platform.hostname} · ${capabilities.platform.os_name}` : unreported}
            action={
              <Badge tone={agentDown ? 'bad' : device ? 'ok' : 'neutral'} dot>
                {agentDown ? 'offline' : device ? 'live' : 'unknown'}
              </Badge>
            }
          />
          <div className="px-4 py-3.5">
            {!device ? (
              agentDown ? (
                <Empty
                  title="mesh-agent is not answering"
                  hint="Start mesh-agent on this device, or check that its control port matches the value in Settings."
                />
              ) : (
                <Loading label="Reading resources…" />
              )
            ) : (
              <div className="space-y-3.5">
                <ResourceRow
                  label="CPU"
                  reading={cpuLoad !== null ? formatPercent(cpuLoad) : '—'}
                  meter={cpuLoad}
                  tone={cpuConstrained ? 'warn' : 'accent'}
                  note={
                    cpuCeiling !== null
                      ? cpuConstrained
                        ? `above the ${cpuCeiling}% ceiling — new work offloads`
                        : `ceiling for remote work is ${cpuCeiling}%`
                      : undefined
                  }
                  detail={cpu ? `${cpu.model} · ${cpu.logical_cores} threads` : undefined}
                />
                <ResourceRow
                  label="Memory"
                  reading={
                    memory
                      ? `${formatBytes(memory.available_bytes)} free of ${formatBytes(memory.total_bytes)}`
                      : '—'
                  }
                  meter={memUsedPct}
                  tone={memory && memory.pressure_percent >= 85 ? 'warn' : 'accent'}
                  note={memory ? `${formatPercent(memory.pressure_percent)} pressure` : undefined}
                />
                {gpu ? (
                  <ResourceRow
                    label="GPU"
                    reading={
                      gpu.total_vram_bytes > 0
                        ? `${gpu.model} · ${formatBytes(gpu.total_vram_bytes)}`
                        : gpu.model
                    }
                    meter={null}
                    tone="neutral"
                    note={gpu.backend ? `${gpu.backend} backend` : undefined}
                  />
                ) : (
                  <div className="flex items-baseline justify-between border-b pb-2 text-[11.5px]" style={{ borderColor: 'var(--hairline)' }}>
                    <span style={{ color: 'var(--ink-3)' }}>GPU</span>
                    <Unavailable reason="this device reports no GPU" />
                  </div>
                )}

                {policy && (
                  <div className="pt-0.5">
                    <ScopeLabel>Reserved for the host</ScopeLabel>
                    <div className="mt-1.5 grid grid-cols-2 gap-x-4 gap-y-1 text-[11px] sm:grid-cols-3" style={{ color: 'var(--ink-3)' }}>
                      <span>
                        <span className="mono" style={{ color: 'var(--ink)' }}>{formatPercent(policy.reserve_cpu_percent)}</span> CPU
                      </span>
                      <span>
                        <span className="mono" style={{ color: 'var(--ink)' }}>{formatBytes(policy.reserve_memory_bytes)}</span> RAM
                      </span>
                      <span>
                        <span className="mono" style={{ color: 'var(--ink)' }}>{policy.max_concurrent_tasks}</span> max tasks
                      </span>
                    </div>
                  </div>
                )}
              </div>
            )}
          </div>
        </Panel>

        {/* --- Join another device ----------------------------------------- */}
        <Panel>
          <PanelHead
            title="Add a device"
            detail={
              isAdmin
                ? 'On the other device (Windows or Android), open Mesh-Compute and enter this code.'
                : 'A worker shares this room; only the host can invite new devices.'
            }
          />
          <div className="px-4 py-3.5">
            {isAdmin ? (
              <>
                <div
                  className="rounded-md border px-3 py-2.5 text-center"
                  style={{ borderColor: 'var(--accent-line)', background: 'var(--accent-wash)' }}
                >
                  <p className="text-[9.5px] font-semibold uppercase" style={{ color: 'var(--accent-ink)', letterSpacing: '0.1em' }}>
                    Join code
                  </p>
                  <p className="mono mt-1 select-all text-[26px] font-bold leading-none tracking-[0.18em]" style={{ color: 'var(--accent-ink)' }}>
                    {roomSession?.pairing_code?.code || '······'}
                  </p>
                  <p className="mt-1.5 text-[10.5px]" style={{ color: 'var(--accent-ink)', opacity: 0.75 }}>
                    {roomSession?.pairing_code?.expires_at_ms
                      ? `expires in ~${Math.max(1, Math.round((roomSession.pairing_code.expires_at_ms - Date.now()) / 60000))} min`
                      : 'ask the host for a fresh code'}
                  </p>
                  {hostAddress && roomSession?.pairing_code?.code && (
                    <p className="mt-1 text-[10px] leading-snug" style={{ color: 'var(--accent-ink)', opacity: 0.7 }}>
                      Or send the invite{' '}
                      <span className="mono select-all">
                        {roomSession.pairing_code.code}@{hostAddress}
                      </span>{' '}
                      - the other device can paste it as-is.
                    </p>
                  )}
                </div>

                <div className="mt-3 space-y-1">
                  <ScopeLabel>Host address on the LAN</ScopeLabel>
                  <div className="mt-1 flex items-center justify-between gap-2 rounded-md border px-2.5 py-1.5" style={{ borderColor: 'var(--line-strong)' }}>
                    <span className="mono min-w-0 truncate text-[12px]" style={{ color: 'var(--ink)' }}>
                      {hostAddress ?? 'not reported'}
                    </span>
                    {hostAddress && (
                      <button type="button" onClick={() => copy(hostAddress, 'Host address')} className="btn-quiet btn-sm shrink-0">
                        Copy
                      </button>
                    )}
                  </div>
                  {otherIps.length > 0 && (
                    <p className="text-[10.5px]" style={{ color: 'var(--ink-3)' }}>
                      Also on: {otherIps.map((ip) => `${ip}:8080`).join(', ')}
                    </p>
                  )}
                </div>

                <div className="mt-3 flex items-center gap-2">
                  <button
                    type="button"
                    className="btn-secondary btn-sm"
                    disabled={!isAdmin}
                    onClick={() => {
                      api.pairing().then(() => session.refetch()).catch(() => {})
                    }}
                  >
                    New code
                  </button>
                  {roomSession?.pairing_code?.code && (
                    <button
                      type="button"
                      className="btn-quiet btn-sm"
                      onClick={() => copy(roomSession.pairing_code!.code, 'Join code')}
                    >
                      Copy code
                    </button>
                  )}
                  {roomSession?.pairing_code?.code && hostAddress && (
                    <button
                      type="button"
                      className="btn-quiet btn-sm"
                      onClick={() =>
                        copy(
                          `${roomSession.pairing_code!.code}@${hostAddress}`,
                          'Invite',
                        )
                      }
                    >
                      Copy invite
                    </button>
                  )}
                  {copyNotice && (
                    <span className="text-[11px]" style={{ color: 'var(--ok)' }}>
                      {copyNotice}
                    </span>
                  )}
                </div>
              </>
            ) : (
              <div className="space-y-2">
                <p className="text-[12px] leading-relaxed" style={{ color: 'var(--ink-2)' }}>
                  You joined this room as a worker. The host's join code is shown on the host
                  device; ask them if you need to add another machine.
                </p>
                <KeyValue label="Room" value={roomSession?.cluster.room_name ?? '—'} />
                <KeyValue label="Your node" value={nodeId ? shortId(nodeId, 16) : '—'} mono />
                <KeyValue label="Role" value={roomSession?.role ?? 'MEMBER'} mono />
              </div>
            )}
          </div>
        </Panel>
      </div>

      {/* --- Running here ------------------------------------------------- */}
      <Panel>
        <PanelHead
          title="Running on this device"
          detail="Tasks mesh-agent is executing locally right now."
          action={
            <Badge tone={activeLocal.length > 0 ? 'accent' : 'neutral'}>
              {activeLocal.length} active
            </Badge>
          }
        />
        {cancelError && (
          <div className="px-4 pt-3">
            <ErrorNote message={cancelError} />
          </div>
        )}
        {activeLocal.length === 0 ? (
          <Empty
            title="Nothing running here"
            hint="When this device is busy, mesh-agent may move eligible work to another node; that appears under Offloaded below."
          />
        ) : (
          <table className="dt">
            <thead>
              <tr>
                <th>Task</th>
                <th>State</th>
                <th className="text-right">Elapsed</th>
                <th />
              </tr>
            </thead>
            <tbody>
              {activeLocal.map((task) => (
                <tr key={task.task_id}>
                  <td>
                    <p className="font-medium" style={{ color: 'var(--ink)' }}>
                      {task.name}
                    </p>
                    <p className="mono text-[10.5px]" style={{ color: 'var(--ink-4)' }}>
                      {shortId(task.task_id, 18)}
                    </p>
                  </td>
                  <td>
                    <Badge tone={stateTone(task.state)}>{task.state}</Badge>
                  </td>
                  <td className="mono text-right">{formatDuration(task.duration_ms)}</td>
                  <td className="text-right">
                    <button
                      type="button"
                      className="btn-quiet btn-sm"
                      disabled={cancelling === task.task_id}
                      onClick={() => void cancelLocal(task)}
                    >
                      {cancelling === task.task_id ? '…' : 'Cancel'}
                    </button>
                  </td>
                </tr>
              ))}
            </tbody>
          </table>
        )}
      </Panel>

      <div className="grid gap-4 lg:grid-cols-2">
        {/* --- Offloaded out ---------------------------------------------- */}
        <Panel>
          <PanelHead
            title="Offloaded from here"
            detail="Work this device handed to another node."
          />
          {offloaded.length === 0 ? (
            <Empty
              title="Nothing offloaded"
              hint="Offload happens automatically when a local task exceeds this device's policy headroom."
            />
          ) : (
            <table className="dt">
              <thead>
                <tr>
                  <th>Task</th>
                  <th>Ran on</th>
                  <th className="text-right">State</th>
                </tr>
              </thead>
              <tbody>
                {offloaded.map((task) => (
                  <tr key={task.task_id}>
                    <td>
                      <p className="truncate font-medium" style={{ color: 'var(--ink)' }}>
                        {task.name}
                      </p>
                      <p className="mono text-[10.5px]" style={{ color: 'var(--ink-4)' }}>
                        {formatRelative(task.created_at_ms)}
                      </p>
                    </td>
                    <td className="truncate">
                      {task.assigned_node_name || shortId(task.assigned_node_id ?? '', 12)}
                    </td>
                    <td className="text-right">
                      <Badge tone={stateTone(task.state)}>{task.state.toLowerCase()}</Badge>
                    </td>
                  </tr>
                ))}
              </tbody>
            </table>
          )}
        </Panel>

        {/* --- Recent local history -------------------------------------- */}
        <Panel>
          <PanelHead title="Recent runs here" detail="Most recent tasks this agent executed." />
          {recentLocal.length === 0 ? (
            <Empty title="No runs yet" hint="Completed and failed runs are listed here with their exit code." />
          ) : (
            <table className="dt">
              <thead>
                <tr>
                  <th>Task</th>
                  <th>Exit</th>
                  <th className="text-right">Duration</th>
                </tr>
              </thead>
              <tbody>
                {recentLocal.map((task) => (
                  <tr key={task.task_id}>
                    <td>
                      <p className="truncate font-medium" style={{ color: 'var(--ink)' }}>
                        {task.name}
                      </p>
                      <p className="mono text-[10.5px]" style={{ color: 'var(--ink-4)' }}>
                        {formatRelative(task.started_ms)}
                      </p>
                    </td>
                    <td className="mono">
                      {task.exit_code === 0 ? (
                        <span style={{ color: 'var(--ok)' }}>0</span>
                      ) : (
                        <span style={{ color: 'var(--bad)' }}>{task.exit_code}</span>
                      )}
                    </td>
                    <td className="mono text-right">{formatDuration(task.duration_ms)}</td>
                  </tr>
                ))}
              </tbody>
            </table>
          )}
        </Panel>
      </div>
    </div>
  )
}

/** One resource line: label, reading, meter, optional explanation. */
function ResourceRow({
  label,
  reading,
  meter,
  tone,
  note,
  detail,
}: {
  label: string
  reading: string
  meter: number | null
  tone: 'accent' | 'warn' | 'neutral'
  note?: string
  detail?: string
}) {
  return (
    <div>
      <div className="flex items-baseline justify-between gap-3">
        <span className="text-[11.5px] font-medium" style={{ color: 'var(--ink-2)' }}>
          {label}
        </span>
        <span className="mono text-[11.5px]" style={{ color: 'var(--ink)' }}>
          {reading}
        </span>
      </div>
      {meter !== null && <Meter value={meter} tone={tone} className="mt-1.5" />}
      {(detail || note) && (
        <p className="mt-1 text-[10.5px]" style={{ color: 'var(--ink-3)' }}>
          {detail}
          {detail && note ? ' · ' : ''}
          {note}
        </p>
      )}
    </div>
  )
}
