import { useCallback, useMemo, useState } from 'react'
import {
  api,
  formatBytes,
  formatDuration,
  formatRelative,
  isUnauthorized,
  isUnreachable,
  shortId,
  taskLatency,
  taskReason,
  type CoordinatorTask,
} from '../services/api'
import { useApi } from '../hooks/useApi'
import {
  Badge,
  Empty,
  ErrorNote,
  Loading,
  Panel,
  PanelHead,
  stateTone,
} from './ui'

// ---------------------------------------------------------------------------
// Tasks is the room's ledger: everything the coordinator has scheduled, who is
// running it, where it came from, and how it ended. Read-only except for
// cancelling work still in flight. Nothing here submits work — offloading is a
// decision mesh-agent makes on the device that owns the task.
//
// The ledger is scoped twice. A room starts its ledger at zero when it is
// created, and a device only sees tasks created after it joined. Both rules are
// enforced by the coordinator from the id passed here; the UI never filters
// away another device's work on its own.
// ---------------------------------------------------------------------------

const TERMINAL = new Set(['COMPLETED', 'FAILED', 'CANCELLED'])
const STATES = ['ALL', 'PENDING', 'ASSIGNED', 'RUNNING', 'COMPLETED', 'FAILED', 'CANCELLED'] as const

export default function TasksView({
  nodeId,
  isAdmin,
}: {
  nodeId: string | null
  isAdmin: boolean
}) {
  const fetcher = useCallback(
    () => api.coordinatorTasks(isAdmin ? null : nodeId),
    [isAdmin, nodeId],
  )
  const tasks = useApi(fetcher, 5000)

  const [query, setQuery] = useState('')
  const [state, setState] = useState<string>('ALL')
  const [busy, setBusy] = useState<string | null>(null)
  const [actionError, setActionError] = useState<string | null>(null)

  const rows = useMemo(() => {
    const list = tasks.data ?? []
    const needle = query.trim().toLowerCase()
    return list
      .filter((task) => state === 'ALL' || task.state.toUpperCase() === state)
      .filter((task) => {
        if (!needle) return true
        return (
          task.name.toLowerCase().includes(needle) ||
          task.task_id.toLowerCase().includes(needle) ||
          (task.assigned_node_name ?? '').toLowerCase().includes(needle) ||
          (task.submitted_by_name ?? '').toLowerCase().includes(needle) ||
          task.origin_node_id.toLowerCase().includes(needle)
        )
      })
      .sort((a, b) => b.created_at_ms - a.created_at_ms)
  }, [tasks.data, state, query])

  const counts = useMemo(() => {
    const list = tasks.data ?? []
    return {
      total: list.length,
      active: list.filter((t) => !TERMINAL.has(t.state.toUpperCase())).length,
      failed: list.filter((t) => t.state.toUpperCase() === 'FAILED').length,
    }
  }, [tasks.data])

  async function cancel(task: CoordinatorTask) {
    setBusy(task.task_id)
    setActionError(null)
    try {
      await api.cancelCoordinatorTask(task.task_id)
      tasks.refetch()
    } catch (e) {
      setActionError(e instanceof Error ? e.message : String(e))
    } finally {
      setBusy(null)
    }
  }

  const unauthorized = isUnauthorized(tasks.error)
  const unreachable = isUnreachable(tasks.error)

  return (
    <div className="space-y-4">
      <Panel>
        <PanelHead
          title="Room task ledger"
          detail={
            isAdmin
              ? 'Everything in this room, from the moment it was created. Newest first.'
              : 'Tasks since this device joined the room. Newest first.'
          }
          action={
            <div className="flex items-center gap-2">
              <Badge tone={unreachable ? 'bad' : unauthorized ? 'warn' : 'neutral'}>
                {unreachable
                  ? 'unreachable'
                  : unauthorized
                    ? 'session rejected'
                    : `${counts.total} total`}
              </Badge>
              <button type="button" onClick={() => tasks.refetch()} className="btn-secondary btn-sm">
                Refresh
              </button>
            </div>
          }
        />

        <div className="flex flex-wrap items-center gap-2 border-b px-4 py-2.5" style={{ borderColor: 'var(--line)' }}>
          <input
            value={query}
            onChange={(e) => setQuery(e.target.value)}
            placeholder="Filter by name, id, node…"
            className="input max-w-[260px]"
          />
          <div className="flex flex-wrap items-center gap-1">
            {STATES.map((s) => (
              <button
                key={s}
                type="button"
                onClick={() => setState(s)}
                className="rounded px-2 py-1 text-[11px] font-medium transition-colors"
                style={
                  state === s
                    ? { background: 'var(--accent-wash)', color: 'var(--accent-ink)', boxShadow: 'inset 0 0 0 1px var(--accent-line)' }
                    : { color: 'var(--ink-3)' }
                }
              >
                {s === 'ALL' ? 'All' : s.toLowerCase()}
              </button>
            ))}
          </div>
          <div className="ml-auto flex items-center gap-3 text-[10.5px]" style={{ color: 'var(--ink-3)' }}>
            <span>
              <span className="mono" style={{ color: 'var(--ink)' }}>{counts.active}</span> active
            </span>
            <span>
              <span className="mono" style={{ color: 'var(--bad)' }}>{counts.failed}</span> failed
            </span>
          </div>
        </div>

        {tasks.error && (
          <div className="px-4 pt-3">
            <ErrorNote
              message={
                unauthorized
                  ? `${tasks.error.message}. The coordinator needs a session token; the shell reads it from MESH_DASHBOARD_SESSION or session.token in its own data directory.`
                  : tasks.error.message
              }
            />
          </div>
        )}
        {actionError && (
          <div className="px-4 pt-3">
            <ErrorNote message={actionError} />
          </div>
        )}

        {tasks.loading && !tasks.data ? (
          <Loading label="Reading task ledger…" />
        ) : rows.length === 0 ? (
          <Empty
            title={query || state !== 'ALL' ? 'No task matches this filter' : 'No tasks yet'}
            hint={
              query || state !== 'ALL'
                ? 'Clear the filter to see everything the coordinator has recorded.'
                : 'Tasks appear here when mesh-agent on any device decides to run or offload work.'
            }
          />
        ) : (
          <div className="max-h-[calc(100vh-260px)] overflow-auto">
            <table className="dt">
              <thead>
                <tr>
                  <th>Task</th>
                  <th>State</th>
                  <th>Origin</th>
                  <th>Ran on</th>
                  <th className="text-right">Latency</th>
                  <th className="text-right">Io</th>
                  <th>Reason</th>
                  <th />
                </tr>
              </thead>
              <tbody>
                {rows.map((task) => {
                  const latency = taskLatency(task)
                  const canCancel = !TERMINAL.has(task.state.toUpperCase())
                  return (
                    <tr key={task.task_id}>
                      <td className="max-w-[220px]">
                        <p className="truncate font-medium" style={{ color: 'var(--ink)' }} title={task.name}>
                          {task.name}
                        </p>
                        <p className="mono text-[10px]">
                          <span style={{ color: 'var(--ink-4)' }}>{shortId(task.task_id, 16)}</span>
                          <span style={{ color: 'var(--ink-4)' }}> · {formatRelative(task.created_at_ms)}</span>
                        </p>
                      </td>
                      <td>
                        <Badge tone={stateTone(task.state)}>{task.state.toLowerCase()}</Badge>
                        {task.attempts > 1 && (
                          <p className="mt-0.5 text-[10px]" style={{ color: 'var(--warn)' }}>
                            attempt {task.attempts}
                          </p>
                        )}
                      </td>
                      <td className="max-w-[130px] truncate" title={task.submitted_by_name || task.origin_node_id}>
                        {task.submitted_by_name || shortId(task.origin_node_id, 12)}
                      </td>
                      <td className="max-w-[130px] truncate">
                        {task.assigned_node_name ? (
                          task.assigned_node_name
                        ) : (
                          <span style={{ color: 'var(--ink-4)' }}>unassigned</span>
                        )}
                      </td>
                      <td className="mono text-right whitespace-nowrap">
                        {latency !== null ? formatDuration(latency) : '—'}
                      </td>
                      <td className="mono text-right whitespace-nowrap text-[11px]">
                        {task.input_bytes > 0 || task.output_bytes > 0
                          ? `${formatBytes(task.input_bytes)}→${formatBytes(task.output_bytes)}`
                          : '—'}
                      </td>
                      <td className="max-w-[220px]">
                        <p className="truncate text-[11px]" style={{ color: 'var(--ink-3)' }} title={taskReason(task)}>
                          {taskReason(task) || '—'}
                        </p>
                        {task.error && (
                          <p className="truncate text-[10.5px]" style={{ color: 'var(--bad)' }} title={task.error}>
                            {task.error}
                          </p>
                        )}
                      </td>
                      <td className="text-right">
                        {canCancel && (
                          <button
                            type="button"
                            className="btn-quiet btn-sm"
                            disabled={busy === task.task_id}
                            onClick={() => void cancel(task)}
                          >
                            {busy === task.task_id ? '…' : 'Cancel'}
                          </button>
                        )}
                      </td>
                    </tr>
                  )
                })}
              </tbody>
            </table>
          </div>
        )}
      </Panel>
    </div>
  )
}
