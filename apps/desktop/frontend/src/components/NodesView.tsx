import { useCallback, useMemo, useEffect, useState } from 'react'
import {
  api,
  formatBytes,
  formatPercent,
  formatRelative,
  isUnauthorized,
  isUnreachable,
  shortId,
  type CoordinatorNode,
} from '../services/api'
import { useApi } from '../hooks/useApi'
import {
  Badge,
  Empty,
  ErrorNote,
  Figure,
  Loading,
  Panel,
  PanelHead,
  Unavailable,
  nodeTone,
} from './ui'

// ---------------------------------------------------------------------------
// Nodes is the room roster: one row per device running mesh-agent. Phones and
// desktops appear the same way; the OS column is what tells them apart, and the
// capability columns are what actually decide whether a task can run there.
// ---------------------------------------------------------------------------

function sortedNodes(nodes: CoordinatorNode[]): CoordinatorNode[] {
  const rank: Record<string, number> = { online: 0, suspect: 1, offline: 2 }
  return [...nodes].sort((a, b) => {
    const left = rank[a.status.toLowerCase()] ?? 3
    const right = rank[b.status.toLowerCase()] ?? 3
    if (left !== right) return left - right
    return a.display_name.localeCompare(b.display_name)
  })
}

/** A compact OS label: `Windows 11`, `Android 14`, etc. */
function osLabel(node: CoordinatorNode): string {
  if (!node.os_name) return '—'
  const version = node.os_version ? ` ${node.os_version}` : ''
  return `${node.os_name}${version}`
}

export default function NodesView({ nodeId }: { nodeId: string | null }) {
  const [blocked, setBlocked] = useState<string[]>([])
  useEffect(() => {
    api.blocked().then(setBlocked).catch(() => {})
  }, [])
  const fetcher = useCallback(() => api.coordinatorNodes(), [])
  const nodes = useApi(fetcher, 5000)

  const rows = useMemo(() => sortedNodes(nodes.data ?? []), [nodes.data])
  const online = rows.filter((node) => node.status.toLowerCase() === 'online').length
  const memory = rows.reduce((total, node) => total + (node.status.toLowerCase() === 'online' ? node.memory_available_bytes : 0), 0)
  const phones = rows.filter((node) => /android|ios/i.test(node.os_name)).length
  const gpus = rows.filter((node) => Boolean(node.gpu_model)).length

  const unauthorized = isUnauthorized(nodes.error)
  const unreachable = isUnreachable(nodes.error)

  return (
    <div className="space-y-4">
      <Panel>
        <div className="grid grid-cols-2 divide-x lg:grid-cols-4" style={{ borderColor: 'var(--line)' }}>
          <Figure label="Members" value={rows.length} hint={`${online} online now`} />
          <Figure label="Free memory" value={formatBytes(memory)} hint="sum of online members" />
          <Figure label="Phones" value={phones} hint={phones > 0 ? 'Android devices in the room' : 'none joined'} />
          <Figure label="With a GPU" value={gpus} hint="can take GPU-bound work" />
        </div>
      </Panel>

      <Panel>
        <PanelHead
          title="Room roster"
          detail="Devices that joined this room with mesh-agent. Each decides for itself what it runs."
          action={
            <div className="flex items-center gap-2">
              <Badge tone={unreachable ? 'bad' : unauthorized ? 'warn' : online > 0 ? 'ok' : 'neutral'} dot>
                {unreachable ? 'unreachable' : unauthorized ? 'session rejected' : `${online}/${rows.length} online`}
              </Badge>
              <button type="button" onClick={() => nodes.refetch()} className="btn-secondary btn-sm">
                Refresh
              </button>
            </div>
          }
        />

        {nodes.error && (
          <div className="px-4 pt-3">
            <ErrorNote
              message={
                unauthorized
                  ? `${nodes.error.message}. The coordinator needs a session token; the shell reads it from MESH_DASHBOARD_SESSION or session.token in its own data directory.`
                  : nodes.error.message
              }
            />
          </div>
        )}

        {nodes.loading && !nodes.data ? (
          <Loading label="Reading room members…" />
        ) : rows.length === 0 ? (
          <Empty
            title="No member has registered"
            hint="Start mesh-agent on a device pointed at this room; it appears here on its next heartbeat."
          />
        ) : (
          <>
            <div className="space-y-2.5 p-3 md:hidden">
              {rows.map((node) => {
                const isMine = node.node_id === nodeId
                const memPct =
                  node.memory_total_bytes > 0
                    ? Math.max(0, Math.round(100 - (node.memory_available_bytes / node.memory_total_bytes) * 100))
                    : null
                return (
                  <div
                    key={node.node_id}
                    className="rounded-lg border p-3 space-y-2"
                    style={{ borderColor: 'var(--line)', background: 'var(--bg)' }}
                  >
                    <div className="flex items-start justify-between gap-2">
                      <div className="min-w-0">
                        <div className="flex flex-wrap items-center gap-1.5">
                          <p className="truncate font-medium text-[13px]" style={{ color: 'var(--ink)' }}>
                            {node.display_name || shortId(node.node_id, 12)}
                          </p>
                          {isMine && <Badge tone="accent">you</Badge>}
                        </div>
                        <p className="mono truncate text-[10px]" style={{ color: 'var(--ink-4)' }}>
                          {osLabel(node)} {node.architecture ? `· ${node.architecture}` : ''} · {node.role.toLowerCase()}
                        </p>
                      </div>
                      <Badge tone={nodeTone(node.status)} dot>
                        {node.status.toLowerCase()}
                      </Badge>
                    </div>

                    <div className="grid grid-cols-2 gap-2 text-[11px]">
                      <div>
                        <p style={{ color: 'var(--ink-4)' }}>CPU</p>
                        <p className="truncate font-medium" style={{ color: 'var(--ink-2)' }}>
                          {node.cpu_model || '—'}
                        </p>
                        <p className="mono text-[10px]" style={{ color: 'var(--ink-3)' }}>
                          {node.cpu_cores > 0 ? `${node.cpu_cores} cores · ` : ''}
                          {formatPercent(node.cpu_utilization)} used
                        </p>
                      </div>
                      <div>
                        <p style={{ color: 'var(--ink-4)' }}>Memory & Storage</p>
                        <p className="mono font-medium" style={{ color: 'var(--ink-2)' }}>
                          {node.memory_total_bytes > 0
                            ? `${formatBytes(node.memory_available_bytes)} / ${formatBytes(node.memory_total_bytes)}`
                            : '—'}
                        </p>
                        <p className="mono text-[10px]" style={{ color: 'var(--ink-3)' }}>
                          {memPct !== null ? `${memPct}% RAM · ` : ''}
                          {node.storage_available_bytes > 0 ? `${formatBytes(node.storage_available_bytes)} free` : 'disk —'}
                        </p>
                      </div>
                    </div>

                    <div className="flex flex-wrap items-center justify-between gap-2 border-t pt-2 text-[10.5px]" style={{ borderColor: 'var(--hairline)', color: 'var(--ink-3)' }}>
                      <span className="truncate">
                        GPU: {node.gpu_model || 'none'}
                        {node.vram_total_bytes > 0 ? ` (${formatBytes(node.vram_total_bytes)})` : ''}
                      </span>
                      <span className="mono shrink-0">
                        q={node.queue_depth} · {Number.isFinite(node.rtt_ms) ? `${Math.round(node.rtt_ms)} ms` : '—'} · {formatRelative(node.last_seen_ms)}
                      </span>
                    </div>
                  </div>
                )
              })}
            </div>

            <div className="hidden overflow-auto md:block">
              <table className="dt">
                <thead>
                  <tr>
                    <th>Device</th>
                    <th>Platform</th>
                    <th>CPU</th>
                    <th className="text-right">Memory / Disk</th>
                    <th>GPU</th>
                    <th className="text-right">Queue</th>
                    <th className="text-right">RTT</th>
                    <th className="text-right">Seen</th>
                  </tr>
                </thead>
                <tbody>
                  {rows.map((node) => {
                    const isMine = node.node_id === nodeId
                    const memPct =
                      node.memory_total_bytes > 0
                        ? Math.max(0, Math.round(100 - (node.memory_available_bytes / node.memory_total_bytes) * 100))
                        : null
                    return (
                      <tr key={node.node_id}>
                        <td className="max-w-[190px]">
                          <div className="flex items-center gap-1.5">
                            <p className="truncate font-medium" style={{ color: 'var(--ink)' }} title={node.display_name}>
                              {node.display_name || shortId(node.node_id, 12)}
                            </p>
                            {isMine && <Badge tone="accent">you</Badge>}
                          </div>
                          <p className="mono text-[10px]" style={{ color: 'var(--ink-4)' }}>
                            {shortId(node.node_id, 14)} · {node.role.toLowerCase()}
                            {node.trust_state && node.trust_state.toLowerCase() !== 'trusted'
                              ? ` · ${node.trust_state.toLowerCase()}`
                              : ''}
                          </p>
                        </td>
                        <td className="max-w-[150px]">
                          <p className="truncate text-[11.5px]" title={osLabel(node)}>
                            {osLabel(node)}{node.architecture ? ` (${node.architecture})` : ''}
                          </p>
                          <div className="mt-0.5 flex items-center gap-1">
                            <Badge tone={nodeTone(node.status)} dot>
                              {node.status.toLowerCase()}
                            </Badge>
                          </div>
                        </td>
                        <td className="max-w-[200px]">
                          <p className="truncate text-[11.5px]" title={node.cpu_model}>
                            {node.cpu_model || <Unavailable reason="the node reported no CPU model" />}
                          </p>
                          <p className="text-[10px]" style={{ color: 'var(--ink-4)' }}>
                            {node.cpu_cores > 0 ? `${node.cpu_cores} threads · ` : ''}
                            {formatPercent(node.cpu_utilization)} busy
                          </p>
                        </td>
                        <td className="text-right whitespace-nowrap">
                          {node.memory_total_bytes > 0 ? (
                            <>
                              <p className="mono text-[11.5px]">{formatBytes(node.memory_available_bytes)} free</p>
                              <p className="text-[10px]" style={{ color: 'var(--ink-4)' }}>
                                of {formatBytes(node.memory_total_bytes)}
                                {memPct !== null ? ` · ${memPct}% used` : ''}
                                {node.storage_available_bytes > 0 ? ` · ${formatBytes(node.storage_available_bytes)} disk` : ''}
                              </p>
                            </>
                          ) : (
                            <Unavailable reason="the node reported no memory totals" />
                          )}
                        </td>
                        <td className="max-w-[140px]">
                          {node.gpu_model ? (
                            <>
                              <p className="truncate text-[11.5px]" title={node.gpu_model}>
                                {node.gpu_model}
                              </p>
                              {node.vram_total_bytes > 0 && (
                                <p className="text-[10px]" style={{ color: 'var(--ink-4)' }}>
                                  {formatBytes(node.vram_total_bytes)} VRAM
                                </p>
                              )}
                            </>
                          ) : (
                            <span className="text-[11.5px]" style={{ color: 'var(--ink-4)' }}>
                              none
                            </span>
                          )}
                        </td>
                        <td className="mono text-right">{node.queue_depth}</td>
                        <td className="mono text-right whitespace-nowrap">
                          {Number.isFinite(node.rtt_ms) ? `${Math.round(node.rtt_ms)} ms` : '—'}
                        </td>
                        <td className="text-right whitespace-nowrap text-[11px]" style={{ color: 'var(--ink-3)' }}>
                          {formatRelative(node.last_seen_ms)}
                        </td>
                      </tr>
                    )
                  })}
                </tbody>
              </table>
            </div>
          </>
        )}
      </Panel>

      {rows.length > 0 && (
        <Panel>
          <PanelHead
            title="Runtimes offered"
            detail="A task can only be placed on a node that advertises a runtime it can execute."
          />
          <div className="space-y-2 px-4 py-3">
            {rows.map((node) => (
              <div key={node.node_id} className="flex flex-wrap items-center gap-2 border-b pb-2 last:border-0 last:pb-0" style={{ borderColor: 'var(--hairline)' }}>
                <span className="w-[150px] shrink-0 truncate text-[11.5px]" style={{ color: 'var(--ink-2)' }}>
                  {node.display_name || shortId(node.node_id, 12)}
                </span>
                {node.runtimes.length > 0 ? (
                  node.runtimes.map((runtime) => (
                    <Badge key={runtime} tone="neutral">
                      {runtime}
                    </Badge>
                  ))
                ) : (
                  <span className="text-[11px]" style={{ color: 'var(--ink-4)' }}>
                    none reported
                  </span>
                )}
                {api.isDesktop && node.node_id !== nodeId && (
                  <button
                    type="button"
                    className="btn-quiet btn-sm ml-auto"
                    title="A blocked device cannot send work here or open shared apps"
                    onClick={() =>
                      api.blocked(node.node_id, !blocked.includes(node.node_id)).then(setBlocked).catch(() => {})
                    }
                  >
                    {blocked.includes(node.node_id) ? 'Unblock' : 'Block'}
                  </button>
                )}
              </div>
            ))}
          </div>
        </Panel>
      )}
    </div>
  )
}
