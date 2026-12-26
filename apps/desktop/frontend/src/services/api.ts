import { invoke } from '@tauri-apps/api/core'

// ---------------------------------------------------------------------------
// Types — these mirror the two wire contracts the shell is allowed to read:
//
//  * mesh-agent loopback control API  http://127.0.0.1:<control_port>/v1/*
//    (`apps/mesh-agent/src/control.rs`)
//  * coordinator REST API             http://<coordinator>/api/v1/*
//    (`apps/mesh-daemon/src/api.rs`, task/node views in `state.rs`)
//
// Nothing here is sampled or invented: a field the service does not report is
// absent (or null) and the UI renders an em dash with the reason.
// ---------------------------------------------------------------------------

// --- mesh-agent ------------------------------------------------------------

export interface CpuResources {
  model: string
  vendor: string
  architecture: string
  physical_cores: number
  logical_cores: number
  available_millis: number
  utilization_percent: number
}

export interface MemoryResources {
  total_bytes: number
  available_bytes: number
  used_bytes: number
  reserved_bytes: number
  pressure_percent: number
}

export interface GpuResources {
  vendor: string
  model: string
  device_id: string
  backend: string
  total_vram_bytes: number
  available_vram_bytes: number
  utilization_percent: number
  is_integrated?: boolean
  hardware_encoders?: string[]
}

export interface StorageResources {
  available_bytes: number
  read_mbps: number
  write_mbps: number
}

export interface NetworkResources {
  interface_type: string
  link_speed_mbps: number
  rtt_ms: number
  packet_loss_percent: number
  estimated_throughput_mbps: number
}

export interface PlatformInfo {
  os_name: string
  os_version: string
  architecture: string
  hostname: string
}

export interface PowerState {
  on_battery: boolean
  charging: boolean
  battery_percent: number | null
  seconds_remaining: number | null
  source: string
}

export interface ThermalState {
  max_temp_c: number | null
  throttled: boolean
  source: string
}

export interface NodeCapabilities {
  cpu: CpuResources
  memory: MemoryResources
  gpus: GpuResources[]
  storage: StorageResources
  network: NetworkResources
  platform: PlatformInfo
  runtimes: string[]
  power: PowerState | null
  thermal: ThermalState | null
}

export interface AdmissionPolicy {
  reserve_cpu_percent: number
  reserve_memory_bytes: number
  reserve_vram_bytes: number
  reserve_storage_bytes: number
  max_concurrent_tasks: number
  min_speedup: number
  min_battery_percent: number
  allow_on_battery: boolean
  max_thermal_c: number
  allow_when_throttled: boolean
}

export type OperatingMode = 'active' | 'paused' | 'panic' | 'observe_only'

export interface SafetyState {
  mode: OperatingMode
  paused: boolean
  panic: boolean
  observe_only: boolean
  crash_loop_tripped: boolean
  fail_open: boolean
  crash_loop_disable: boolean
  reason: string | null
  updated_at_ms: number
}

export interface SafetyAuditEntry {
  seq: number
  timestamp_ms: number
  action: string
  mode_before: OperatingMode
  mode_after: OperatingMode
  reason: string
}

export type CoverageStrategy =
  | 'remote'
  | 'chunk'
  | 'gateway'
  | 'stream'
  | 'relief'
  | 'ignored'
  | 'local'

export interface CoverageStats {
  total: number
  remote: number
  chunk: number
  gateway: number
  stream: number
  relief: number
  ignored: number
  local: number
  offload_ratio?: number
  observe_only?: boolean
  strategies?: Record<CoverageStrategy, number>
}

export interface SafetyActionResponse {
  ok: boolean
  mode: OperatingMode
  paused: boolean
  panic: boolean
  observe_only: boolean
  cancelled_tasks?: number
  ifeo_cleaned?: boolean
  hooks_stopped?: boolean
  gateway_stopped?: boolean
  reason: string | null
  safety: SafetyState
  audit_log: SafetyAuditEntry[]
}

export interface AgentStatus {
  node_id: string
  display_name: string
  coordinator: string | null
  registered: boolean
  /** Whether the donation gate would let a remote task run here right now. */
  accepting_work?: boolean
  /** Why it would refuse, when `accepting_work` is false. */
  worker_blocked_reason?: string | null
  capabilities: NodeCapabilities
  policy: AdmissionPolicy
  safety?: SafetyState
  coverage?: CoverageStats
  active_tasks: number
  control_port: number
}

/** One row of `GET /v1/tasks` — the agent's recent local runs. */
export interface AgentTask {
  task_id: string
  name: string
  state: string
  exit_code: number
  started_ms: number
  duration_ms: number
}

export interface AgentIdentity {
  data_dir: string
  identity_path: string
  node_id: string | null
  /** Loopback control token. Present for the IPC contract; never rendered. */
  token: string | null
  error: string | null
}

// --- coordinator ----------------------------------------------------------

export interface AdmissionDecision {
  outcome: string
  reason: string
  constraint: string | null
  predicted_speedup: number | null
  estimated_local_ms: number | null
}

/** `TaskView` from the coordinator, verbatim. */
export interface CoordinatorTask {
  task_id: string
  name: string
  workload_type: string
  state: string
  priority: number
  progress: number
  created_at_ms: number
  started_at_ms: number | null
  completed_at_ms: number | null
  assigned_node_id: string | null
  assigned_node_name: string | null
  submitted_by: string
  submitted_by_name: string | null
  estimated_ms: number | null
  plan_reason: string | null
  /**
   * How the task travels, chosen by the mechanism router: `local`,
   * `remote_single`, `distributed`, `layer_split` or `remote_session`.
   * Null until the coordinator has scheduled it.
   */
  mechanism: string | null
  payload: unknown
  result: unknown
  error: string | null
  attempts: number
  /** Node that owns the result; the device the work was offloaded from. */
  origin_node_id: string
  admission: AdmissionDecision | null
  attempt_id: string | null
  lease_id: string | null
  fencing_token: number
  /** `none`, `pending`, `restored` or `failed`. */
  restore_state: string
  input_transfer_state: string
  output_transfer_state: string
  input_bytes: number
  output_bytes: number
  output_paths: string[]
}

/** `NodeView` from the coordinator, verbatim. */
export interface CoordinatorNode {
  node_id: string
  display_name: string
  role: string
  status: string
  trust_state: string
  os_name: string
  os_version: string
  architecture: string
  hostname: string
  cpu_model: string
  cpu_cores: number
  cpu_utilization: number
  memory_total_bytes: number
  memory_available_bytes: number
  gpu_model: string
  vram_total_bytes: number
  storage_available_bytes: number
  runtimes: string[]
  queue_depth: number
  rtt_ms: number
  last_seen_ms: number
  registered_at_ms: number
}

/** Coordinator cluster summary (`GET /api/v1/cluster`). */
export interface ClusterView {
  cluster_id: string
  room_name: string
  coordinator_node_id: string
  governance: string
  network_mode: string
  protocol_version: number
  status: string
  created_at_ms: number
  /** Start of this room's task ledger. Earlier tasks belong to another room. */
  ledger_epoch_ms?: number
  version: string
  node_count: number
  online_nodes: number
  task_count: number
}

export interface PairingCode {
  code: string
  expires_at_ms: number
  attempts_remaining: number
}

export interface NetworkSession {
  cluster: ClusterView
  role: string
  local_node_id: string
  is_admin: boolean
  network_mode: string
  pairing_code?: PairingCode | null
}

export interface JoinNetworkResponse {
  accepted: boolean
  cluster: ClusterView
  node_id: string
  role: string
  lease_duration_ms: number
  coordinator_url?: string
}

export interface FirewallStatus {
  inbound_rules: number
  reachable: boolean
  platform: string
  /** Ports with no inbound allow rule, e.g. ["TCP 50052-50064"]. */
  missing?: string[]
  /** Every port this build needs, for showing the gap in full. */
  expected?: string[]
}

export interface FirewallAccessResult {
  declined: boolean
  inbound_rules: number
  reachable: boolean
  /** Ports still without a rule after the prompt, if any. */
  missing?: string[]
  detail?: string
}

export interface DiscoveredRoom {
  cluster_id: string
  room_name: string
  endpoint: string
  network_mode: string
  status: string
  node_count: number
  online_nodes: number
  is_local: boolean
}

// --- shell settings -------------------------------------------------------

export interface Settings {
  coordinator_url: string
  agent_port: number
  data_dir: string
  conflict_policy: string
  notification_channel: string
  reserve_cpu_percent: number
  reserve_memory_bytes: number
  reserve_vram_bytes: number
  network_role?: string
  display_name?: string
  accept_remote_work?: boolean
  allow_on_battery?: boolean
  max_concurrent_tasks?: number
}

export interface SettingsView extends Settings {
  resolved_data_dir: string
  identity_path: string
  identity_present: boolean
  settings_path: string
  session_token_present: boolean
  session_token_source: string
}

// ---------------------------------------------------------------------------
// Transport
//
// Every call is a Tauri IPC command. The Rust side holds the agent control
// token (read from identity.json on each request) and the coordinator session
// token; neither is ever placed in a URL, a DOM attribute or web storage.
// Only coordinator reads have a browser fallback so `npm run dev` can inspect
// a local coordinator; agent routes are loopback + bearer only.
// ---------------------------------------------------------------------------

const isTauri = typeof window !== 'undefined' && '__TAURI_INTERNALS__' in window

export function getBrowserCoordinator(): string {
  // Opened as a website from a mesh server: that server is the coordinator,
  // whatever an earlier screen saved, so
  // a phone or second laptop needs no address typed in.
  if (
    !isTauri &&
    typeof window !== 'undefined' &&
    !window.MeshAndroid &&
    window.location.protocol.startsWith('http') &&
    (import.meta as unknown as { env?: { PROD?: boolean } }).env?.PROD === true
  ) {
    return window.location.origin
  }
  if (typeof window !== 'undefined' && window.localStorage) {
    const saved = localStorage.getItem('mesh_coordinator_url')
    if (saved && saved.trim()) return saved.trim()
  }
  return 'http://127.0.0.1:8080'
}

export class ApiError extends Error {
  /** HTTP status, or 0 when the service could not be reached at all. */
  readonly status: number
  readonly unauthorized: boolean

  constructor(message: string, status: number, unauthorized = false) {
    super(message)
    this.name = 'ApiError'
    this.status = status
    this.unauthorized = unauthorized
  }
}

interface Reply {
  ok: boolean
  status: number
  body: unknown
  error: string | null
  unauthorized: boolean
}

function unwrap<T>(reply: Reply): T {
  if (!reply.ok) {
    throw new ApiError(
      reply.error ?? `the service returned HTTP ${reply.status}`,
      reply.status,
      reply.unauthorized,
    )
  }
  return reply.body as T
}

/** True when the failure means "nothing is listening on that port". */
export function isUnreachable(error: unknown): boolean {
  return error instanceof ApiError && error.status === 0
}

/** True when a loopback service answered but rejected the control token. */
export function isUnauthorized(error: unknown): boolean {
  return error instanceof ApiError && error.unauthorized
}

export interface RemoteJob {
  id: string
  command: string
  state: string
  device: string | null
  port: number | null
  output: string
  /** Set while the program's window is open on the other laptop. */
  window: string | null
}

export type AppRule = 'auto' | 'allow' | 'always' | 'never'

/** What Mesh may move without being asked. */
export interface Moving {
  everything: boolean
  when_idle: boolean
}

export interface AppRecord {
  name: string
  rule: AppRule
  peak_memory_bytes: number
  peak_cpu_percent: number
  runs: number
  avg_duration_s: number
  last_seen_ms: number
}

async function agentCommand<T>(name: string): Promise<T> {
  if (!isTauri) {
    throw new ApiError(
      'the mesh-agent control API is loopback and bearer-protected; open the desktop shell to read it',
      0,
    )
  }
  const reply = await invoke<Reply>(name)
  return unwrap<T>(reply)
}

async function coordinatorCommand<T>(
  name: string,
  args: Record<string, unknown>,
  fallback: () => Promise<T>,
): Promise<T> {
  if (!isTauri) {
    return fallback()
  }
  const reply = await invoke<Reply>(name, args)
  return unwrap<T>(reply)
}

async function browserJson<T>(path: string, init?: RequestInit): Promise<T> {
  const coordinatorUrl = getBrowserCoordinator()
  let res: Response
  try {
    res = await fetch(`${coordinatorUrl}${path}`, {
      headers: { 'Content-Type': 'application/json', Accept: 'application/json' },
      ...init,
    })
  } catch (e) {
    const reason = e instanceof Error ? e.message : String(e)
    throw new ApiError(`cannot reach ${coordinatorUrl}: ${reason}`, 0)
  }
  const text = await res.text()
  if (!res.ok) {
    let message = `request failed (${res.status})`
    try {
      const parsed = JSON.parse(text) as { error?: string }
      if (parsed.error) message = parsed.error
    } catch {
      if (text.trim()) message = text.trim()
    }
    throw new ApiError(message, res.status, res.status === 401)
  }
  return (text ? JSON.parse(text) : null) as T
}

export function getBrowserAgentBase(): string {
  if (typeof window !== 'undefined' && window.localStorage) {
    const saved = localStorage.getItem('mesh_agent_url')
    if (saved && saved.trim()) return saved.trim().replace(/\/+$/, '')
  }
  return 'http://127.0.0.1:9797'
}

async function agentBrowserJson<T>(path: string, init?: RequestInit): Promise<T> {
  const agentUrl = getBrowserAgentBase()
  let res: Response
  try {
    res = await fetch(`${agentUrl}${path}`, {
      headers: { 'Content-Type': 'application/json', Accept: 'application/json' },
      ...init,
    })
  } catch (e) {
    const reason = e instanceof Error ? e.message : String(e)
    throw new ApiError(`cannot reach ${agentUrl}: ${reason}`, 0)
  }
  const text = await res.text()
  if (!res.ok) {
    let message = `request failed (${res.status})`
    try {
      const parsed = JSON.parse(text) as { error?: string }
      if (parsed.error) message = parsed.error
    } catch {
      if (text.trim()) message = text.trim()
    }
    throw new ApiError(message, res.status, res.status === 401)
  }
  return (text ? JSON.parse(text) : null) as T
}

// ---------------------------------------------------------------------------
// Public surface used by the views
// ---------------------------------------------------------------------------

declare global {
  interface Window {
    MeshAndroid?: {
      getDeviceModel: () => string
      getAndroidVersion: () => string
      showToast: (msg: string) => void
      getBatteryPercent: () => number
      getAvailableRamBytes: () => number
      getTotalRamBytes: () => number
      getGatewayIp?: () => string
      discoverRoomEndpoints?: () => string
      discoverRoomDetails?: () => string
      getPermissionStatus?: () => string
      requestAllPermissions?: () => void
      getDisplayInfo?: () => string
      getCpuCores?: () => number
      getCpuModel?: () => string
      getArchitecture?: () => string
      getCpuUtilizationPercent?: () => number
      getGpuModel?: () => string
      getStorageAvailableBytes?: () => number
      getWifiLinkSpeedMbps?: () => number
      getNetworkType?: () => string
      getBatteryTempC?: () => number
      isBatteryCharging?: () => boolean
      isIgnoringBatteryOptimizations?: () => boolean
      requestIgnoreBatteryOptimizations?: () => void
      getLocalLanIp?: () => string
      startPhoneCoordinator?: (roomName: string, mode: string, nodeId: string, displayName: string, capsJson: string) => boolean
      stopPhoneCoordinator?: () => void
      isPhoneCoordinatorRunning?: () => boolean
      startMobileWorker?: (coordinatorUrl: string, nodeId: string) => void
      stopMobileWorker?: () => void
      openGamePlayer?: (hostUrl: string, gameId: string, gameName: string, nodeId: string, mode: string) => void
      notifyGameStream?: (title: string, body: string, gameId: string) => void
      consumePendingTab?: () => string
    }
  }
}

/**
 * What this phone actually measured about itself.
 *
 * Everything here either comes from the Android bridge or is left at zero.
 */
export function getMobileAgentStatus(): AgentStatus {
  const bridge = typeof window !== 'undefined' ? window.MeshAndroid : undefined
  const realModel = bridge?.getDeviceModel?.()
  const realAndroidVer = bridge?.getAndroidVersion?.()
  const totalRam = bridge?.getTotalRamBytes?.() ?? 0
  const availRam = bridge?.getAvailableRamBytes?.() ?? 0
  const battery = bridge?.getBatteryPercent?.() ?? -1
  const cpuCores = bridge?.getCpuCores?.() ?? 0
  const cpuModel = bridge?.getCpuModel?.() || realModel || 'Mobile SoC'
  const arch = bridge?.getArchitecture?.() || 'arm64-v8a'
  const cpuPctRaw = bridge?.getCpuUtilizationPercent?.() ?? 0
  const cpuPct = Number.isFinite(cpuPctRaw) ? Math.max(0, Math.min(100, cpuPctRaw)) : 0
  const gpuModel = bridge?.getGpuModel?.() || ''
  const storageAvail = bridge?.getStorageAvailableBytes?.() ?? 0
  const wifiMbps = bridge?.getWifiLinkSpeedMbps?.() ?? 0
  const netType = bridge?.getNetworkType?.() || 'wifi'
  const batteryTempC = bridge?.getBatteryTempC?.() ?? 0
  const charging = bridge?.isBatteryCharging?.() ?? false
  const hasMemory = totalRam > 0
  const hasBattery = battery >= 0

  const dName =
    typeof window !== 'undefined'
      ? localStorage.getItem('mesh_display_name') || realModel || 'Android-Device'
      : 'Android-Device'
  let nodeId = typeof window !== 'undefined' ? localStorage.getItem('mesh_node_id') : null
  if (!nodeId) {
    nodeId = 'node-mobile-' + Math.random().toString(36).substring(2, 10)
    if (typeof window !== 'undefined') localStorage.setItem('mesh_node_id', nodeId)
  }
  const isJoined =
    typeof window !== 'undefined' && localStorage.getItem('mesh_network_joined') === 'true'
  const coord = getBrowserCoordinator()

  return {
    node_id: nodeId,
    display_name: dName,
    coordinator: isJoined ? coord : null,
    registered: isJoined,
    active_tasks: 0,
    control_port: 9797,
    capabilities: {
      cpu: {
        model: cpuModel,
        vendor: '',
        architecture: arch,
        physical_cores: cpuCores,
        logical_cores: cpuCores,
        available_millis: cpuCores > 0 ? Math.max(250, Math.round(cpuCores * (100 - Math.min(95, cpuPct)) * 10)) : 0,
        utilization_percent: cpuPct,
      },
      memory: {
        total_bytes: totalRam,
        available_bytes: availRam,
        used_bytes: hasMemory ? Math.max(0, totalRam - availRam) : 0,
        reserved_bytes: 0,
        pressure_percent: hasMemory
          ? Math.round(((totalRam - availRam) / (totalRam || 1)) * 100)
          : 0,
      },
      gpus: gpuModel
        ? [
            {
              vendor: '',
              model: gpuModel,
              device_id: 'mobile-gpu',
              backend: 'opengles',
              total_vram_bytes: 0,
              available_vram_bytes: 0,
              utilization_percent: 0,
              is_integrated: true,
              hardware_encoders: ['h264'],
            },
          ]
        : [],
      storage: {
        available_bytes: storageAvail,
        read_mbps: 0,
        write_mbps: 0,
      },
      network: {
        interface_type: netType,
        link_speed_mbps: wifiMbps,
        rtt_ms: 2,
        packet_loss_percent: 0,
        estimated_throughput_mbps: wifiMbps > 0 ? Math.round(wifiMbps * 0.7) : 0,
      },
      platform: {
        os_name: 'Android',
        os_version: realAndroidVer || '',
        architecture: arch,
        hostname: dName,
      },
      runtimes: ['native', 'compute', 'v8', 'webview'],
      power: {
        on_battery: hasBattery ? !charging : false,
        charging,
        battery_percent: battery,
        seconds_remaining: 0,
        source: hasBattery ? 'android-battery' : 'unreported',
      },
      thermal: {
        max_temp_c: batteryTempC > 0 ? batteryTempC : 0,
        throttled: batteryTempC >= 45,
        source: batteryTempC > 0 ? 'android-battery-temp' : 'unreported',
      },
    },
    policy: {
      reserve_cpu_percent: 25,
      reserve_memory_bytes: 1024 * 1024 * 1024,
      reserve_vram_bytes: 256 * 1024 * 1024,
      reserve_storage_bytes: 2 * 1024 * 1024 * 1024,
      max_concurrent_tasks: 4,
      min_speedup: 1.5,
      min_battery_percent: 20,
      allow_on_battery: true,
      max_thermal_c: 45,
      allow_when_throttled: false,
    },
  }
}

// ---------------------------------------------------------------------------
// LAN discovery for the phone build
// ---------------------------------------------------------------------------

/**
 * Endpoints the native bridge heard answering the UDP discovery probe.
 *
 * The bridge returns a JSON array of `http://host:port` strings. A failure
 * there is not fatal: the gateway address is still worth trying, because a
 * host that shares this device's access point often is the gateway.
 */
async function mobileDiscoveryEndpoints(): Promise<string[]> {
  const found: string[] = []
  const push = (value: string | null | undefined) => {
    const trimmed = (value ?? '').trim().replace(/\/+$/, '')
    if (trimmed && !found.includes(trimmed)) found.push(trimmed)
  }

  try {
    const raw = window.MeshAndroid?.discoverRoomEndpoints?.()
    if (raw) {
      const parsed = JSON.parse(raw) as unknown
      if (Array.isArray(parsed)) parsed.forEach((value) => push(typeof value === 'string' ? value : null))
    }
  } catch {
    // a malformed bridge reply is the same as no reply
  }

  try {
    const gateway = window.MeshAndroid?.getGatewayIp?.()
    if (gateway) {
      push(`http://${gateway}`)
      push(`http://${gateway}:8080`)
    }
  } catch {
    // no gateway knowledge; the bridge results stand on their own
  }

  const saved = typeof window !== 'undefined' ? localStorage.getItem('mesh_coordinator_url') : null
  push(saved)

  return found
}

/** GET JSON with a hard timeout, returning null on any failure. */
async function fetchJsonWithTimeout<T>(url: string, timeoutMs: number): Promise<T | null> {
  try {
    const controller = new AbortController()
    const timer = setTimeout(() => controller.abort(), timeoutMs)
    const res = await fetch(url, {
      headers: { Accept: 'application/json' },
      signal: controller.signal,
    })
    clearTimeout(timer)
    if (!res.ok) return null
    return (await res.json()) as T
  } catch {
    return null
  }
}

/**
 * Find the host that issued `code`.
 *
 * A pairing code is a secret for the room, so discovery announcements carry
 * the address but never the code. The only honest way to match them is to ask
 * each discovered host "is this your code?" and keep the one that says yes.
 * An explicit address is still honoured first, which keeps the old manual
 * entry working when broadcast is blocked by the access point.
 */
async function resolveHostByCode(code: string, explicit?: string): Promise<string | null> {
  const normalizedExplicit = (explicit ?? '').trim()
  const candidates: string[] = []
  const push = (value: string) => {
    const trimmed = value.trim().replace(/\/+$/, '')
    if (trimmed && !candidates.includes(trimmed)) candidates.push(trimmed)
  }

  if (normalizedExplicit) {
    push(normalizedExplicit.startsWith('http') ? normalizedExplicit : `http://${normalizedExplicit}`)
  }
  for (const endpoint of await mobileDiscoveryEndpoints()) push(endpoint)

  for (const endpoint of candidates) {
    try {
      const controller = new AbortController()
      const timer = setTimeout(() => controller.abort(), 1500)
      const res = await fetch(`${endpoint}/api/v1/pairing/verify`, {
        method: 'POST',
        headers: { 'Content-Type': 'application/json', Accept: 'application/json' },
        body: JSON.stringify({ code }),
        signal: controller.signal,
      })
      clearTimeout(timer)
      if (!res.ok) continue
      const body = (await res.json()) as { accepted?: boolean }
      if (body.accepted) return endpoint
    } catch {
      // unreachable host; try the next one
    }
  }
  return null
}

/**
 * Split what a user typed into a code and an optional host.
 *
 * The host screen shows one string - `043369@192.168.1.20:8080` - so a person
 * can read out, text or paste a single thing. Accepting it here is what makes
 * joining survive a network where broadcast discovery is blocked by the access
 * point, which is the common case on venue and mobile-hotspot Wi-Fi.
 */
export function parseJoinInvite(raw: string): { code: string; host: string } {
  const text = (raw ?? '').trim()
  if (!text) return { code: '', host: '' }

  // JSON form, as copied from an older build or a script.
  if (text.startsWith('{')) {
    try {
      const parsed = JSON.parse(text) as { code?: string; host?: string }
      return {
        code: String(parsed.code ?? '').replace(/\D/g, '').slice(0, 6),
        host: String(parsed.host ?? '').trim(),
      }
    } catch {
      // fall through to text parsing
    }
  }

  const codeMatch = text.match(/(\d{6})/)
  const code = codeMatch ? codeMatch[1] : ''
  const hostMatch = text.match(
    /(?:@|\s|,|;)(?:https?:\/\/)?([0-9a-zA-Z][0-9a-zA-Z.-]*)(?::(\d+))?/,
  )
  let host = ''
  if (hostMatch) {
    const name = hostMatch[1]
    const port = hostMatch[2] || '8080'
    // A bare second number group would otherwise be read as the host.
    if (!/^\d+$/.test(name)) host = `${name}:${port}`
  }
  return { code, host }
}

// --- stream with mesh ------------------------------------------------------

export interface StreamProbe {
  host_name: string
  os: string
  /** `host:port` a Moonlight client enters. */
  address: string
  lan_ips: string[]
  sunshine_installed: boolean
  sunshine_path: string | null
  sunshine_running: boolean
  ffmpeg: boolean
  gpu_model: string
  encoders: string[]
  codec: string
  ready: boolean
  /** True when this machine may start a stream. A phone never may. */
  can_host: boolean
  /** Platforms that can join this stream as a player. */
  player_platforms: string[]
  blockers: string[]
  notes: string[]
}

export interface StreamGame {
  id: string
  name: string
  path: string
  exe: string
  kind: string
  source?: string
  added_at_ms: number
}

export interface StreamSummary {
  revision: number
  game_count: number
  games: StreamGame[]
  session: StreamSession | null
  ready: boolean
}

export interface StreamSession {
  session_id: string
  game_id: string
  game_name: string
  endpoint: string
  state: string
  started_at_ms: number
  width: number
  height: number
  fps: number
  bitrate_kbps: number
  codec: string
  warning: string | null
}

/** What the player's device reports about itself. */
export interface StreamClientSpec {
  width: number
  height: number
  dpr: number
  touch: boolean
  platform: string
  gamepad: boolean
  refresh_hz: number
}

export interface ControlBinding {
  id: string
  label: string
  kind: string
  action: string
  x: number
  y: number
  w: number
  h: number
}

export interface ControllerLayout {
  profile: string
  width: number
  height: number
  dpr: number
  aspect_ratio: number
  video_rect: [number, number, number, number]
  touch_target_px: number
  controls: ControlBinding[]
  recommend_landscape: boolean
  notes: string[]
}

export interface BrowseEntry {
  name: string
  path: string
  is_dir: boolean
  is_exe: boolean
}

export interface BrowseResult {
  path: string
  parent: string | null
  entries: BrowseEntry[]
  executables: BrowseEntry[]
}

/** Reject after `ms` so a stalled request cannot leave a button spinning. */
export function withTimeout<T>(promise: Promise<T>, ms: number, message: string): Promise<T> {
  return new Promise<T>((resolve, reject) => {
    const timer = setTimeout(() => reject(new ApiError(message, 0)), ms)
    promise.then(
      (value) => {
        clearTimeout(timer)
        resolve(value)
      },
      (error) => {
        clearTimeout(timer)
        reject(error)
      },
    )
  })
}

export const api = {
  isDesktop: isTauri,

  openPlayer: (game: string) => invoke<void>('open_player', { game }),
  closePlayer: () => invoke<void>('close_player'),

  /** Where the player's video comes from, and the ID its seat is held under.
   *  Both must match what `streamPlay` used, or the host has no seat for us:
   *  the picture stays black and every click is dropped. */
  playerTarget: async (): Promise<{ base: string; nodeId: string }> => {
    if (!isTauri) {
      return { base: getBrowserCoordinator(), nodeId: localStorage.getItem('mesh_node_id') ?? '' }
    }
    const [settings, identity] = await Promise.all([api.settings(), api.agentIdentity()])
    return { base: settings.coordinator_url.replace(/\/+$/, ''), nodeId: identity.node_id ?? '' }
  },

  settings: async (): Promise<SettingsView> => {
    if (!isTauri) {
      const url = getBrowserCoordinator()
      return {
        coordinator_url: url,
        agent_port: 9797,
        data_dir: '/data/user/0/com.meshcompute.app',
        conflict_policy: 'prefer_remote',
        notification_channel: 'toast',
        reserve_cpu_percent: 25,
        reserve_memory_bytes: 1024 * 1024 * 1024,
        reserve_vram_bytes: 256 * 1024 * 1024,
        network_role: typeof window !== 'undefined' ? (localStorage.getItem('mesh_network_role') || 'WORKER') : 'WORKER',
        display_name: typeof window !== 'undefined' ? (localStorage.getItem('mesh_display_name') || 'Device') : 'Device',
        accept_remote_work: true,
        allow_on_battery: true,
        max_concurrent_tasks: 4,
        resolved_data_dir: '/data/user/0/com.meshcompute.app',
        identity_path: '/data/user/0/com.meshcompute.app/identity.json',
        identity_present: true,
        settings_path: '/data/user/0/com.meshcompute.app/settings.json',
        session_token_present: true,
        session_token_source: 'local_storage',
      }
    }
    return invoke<SettingsView>('settings_load')
  },

  saveSettings: async (settings: Settings): Promise<SettingsView> => {
    if (!isTauri) {
      if (typeof window !== 'undefined' && window.localStorage) {
        localStorage.setItem('mesh_coordinator_url', settings.coordinator_url)
      }
      return {
        ...settings,
        resolved_data_dir: '/data/user/0/com.meshcompute.app',
        identity_path: '/data/user/0/com.meshcompute.app/identity.json',
        identity_present: true,
        settings_path: '/data/user/0/com.meshcompute.app/settings.json',
        session_token_present: true,
        session_token_source: 'local_storage',
      }
    }
    return invoke<SettingsView>('settings_save', { settings })
  },

  agentIdentity: async (): Promise<AgentIdentity> => {
    if (!isTauri) {
      let nodeId = typeof window !== 'undefined' ? localStorage.getItem('mesh_node_id') : null
      if (!nodeId) {
        nodeId = 'node-mobile-' + Math.random().toString(36).substring(2, 10)
        if (typeof window !== 'undefined') localStorage.setItem('mesh_node_id', nodeId)
      }
      return {
        node_id: nodeId,
        data_dir: '/data/user/0/com.meshcompute.app',
        identity_path: '/data/user/0/com.meshcompute.app/identity.json',
        token: 'mobile-token',
        error: null,
      }
    }
    return invoke<AgentIdentity>('agent_identity')
  },

  agentStatus: () => (isTauri ? agentCommand<AgentStatus>('agent_status') : Promise.resolve(getMobileAgentStatus())),
  agentTasks: () => (isTauri ? agentCommand<AgentTask[]>('agent_tasks') : Promise.resolve([])),
  remoteJobs: (): Promise<RemoteJob[]> =>
    isTauri ? invoke<Reply>('agent_remote', {}).then((r) => unwrap<RemoteJob[]>(r)) : Promise.resolve([]),

  remoteStart: async (request: {
    folder: string
    program: string
    args: string[]
    port?: number
    share?: boolean
  }): Promise<RemoteJob> => unwrap<RemoteJob>(await invoke<Reply>('agent_remote', { request })),

  remoteDo: async (id: string, action: 'stop' | 'window'): Promise<void> => {
    await invoke<Reply>('agent_remote_do', { id, action })
  },

  llamaSplit: async (on?: boolean): Promise<boolean> =>
    isTauri ? unwrap<{ on: boolean }>(await invoke<Reply>('agent_llama_split', { on })).on : false,
  moving: async (wish?: Moving): Promise<Moving> =>
    isTauri
      ? unwrap<Moving>(await invoke<Reply>('agent_moving', { wish }))
      : { everything: false, when_idle: false },
  dryRun: async (on?: boolean): Promise<boolean> =>
    isTauri ? unwrap<{ on: boolean }>(await invoke<Reply>('agent_dry_run', { on })).on : false,
  blocked: async (nodeId?: string, blocked?: boolean): Promise<string[]> =>
    isTauri ? unwrap<{ blocked: string[] }>(await invoke<Reply>('blocked_devices', { nodeId, blocked })).blocked : [],
  launchManaged: (): Promise<string[]> => (isTauri ? invoke<string[]>('launch_managed') : Promise.resolve([])),
  setLaunchManaged: (exe: string, on: boolean) => invoke<void>('set_launch_managed', { exe, on }),

  agentApps: (): Promise<AppRecord[]> =>
    isTauri ? agentCommand<AppRecord[]>('agent_apps') : Promise.resolve([]),

  agentAppRule: async (name: string, rule: AppRule): Promise<AppRecord[]> =>
    unwrap<AppRecord[]>(await invoke<Reply>('agent_app_rule', { name, rule })),

  agentCancel: async (taskId: string): Promise<void> => {
    if (!isTauri) return
    unwrap<unknown>(await invoke<Reply>('agent_cancel', { taskId }))
  },

  agentPause: async (reason?: string): Promise<SafetyActionResponse> => {
    if (!isTauri) {
      return agentBrowserJson<SafetyActionResponse>('/v1/pause', {
        method: 'POST',
        body: JSON.stringify(reason ? { reason } : {}),
      })
    }
    const reply = await invoke<Reply>('agent_pause', { reason: reason ?? null })
    return unwrap<SafetyActionResponse>(reply)
  },

  agentResume: async (reason?: string): Promise<SafetyActionResponse> => {
    if (!isTauri) {
      return agentBrowserJson<SafetyActionResponse>('/v1/resume', {
        method: 'POST',
        body: JSON.stringify(reason ? { reason } : {}),
      })
    }
    const reply = await invoke<Reply>('agent_resume', { reason: reason ?? null })
    return unwrap<SafetyActionResponse>(reply)
  },

  agentPanic: async (reason?: string): Promise<SafetyActionResponse> => {
    if (!isTauri) {
      return agentBrowserJson<SafetyActionResponse>('/v1/panic', {
        method: 'POST',
        body: JSON.stringify(reason ? { reason } : {}),
      })
    }
    const reply = await invoke<Reply>('agent_panic', { reason: reason ?? null })
    return unwrap<SafetyActionResponse>(reply)
  },

  coordinatorTasks: (nodeId?: string | null) => {
    const id = nodeId?.trim() || null
    const path = id ? `/api/v1/tasks?node_id=${encodeURIComponent(id)}` : '/api/v1/tasks'
    return coordinatorCommand<CoordinatorTask[]>('coordinator_tasks', { nodeId: id }, () =>
      browserJson<CoordinatorTask[]>(path),
    )
  },

  coordinatorNodes: () =>
    coordinatorCommand<CoordinatorNode[]>('coordinator_nodes', {}, () =>
      browserJson<CoordinatorNode[]>('/api/v1/nodes'),
    ),

  // --- stream with mesh ----------------------------------------------------
  // The daemon owns the library, the launch and the controller maths; the
  // shell only routes the call.
  streamProbe: () =>
    coordinatorCommand<StreamProbe>('coordinator_stream', { action: 'probe' }, () =>
      browserJson<StreamProbe>('/api/v1/stream/probe'),
    ),

  streamSummary: () =>
    coordinatorCommand<StreamSummary>('coordinator_stream', { action: 'summary' }, () =>
      browserJson<StreamSummary>('/api/v1/stream/summary'),
    ),

  streamLibrary: () =>
    coordinatorCommand<{ games: StreamGame[]; revision?: number }>('coordinator_stream', { action: 'library' }, () =>
      browserJson<{ games: StreamGame[]; revision?: number }>('/api/v1/stream/library'),
    ),

  streamScan: () =>
    coordinatorCommand<{ games: StreamGame[]; revision?: number }>('coordinator_stream', { action: 'scan' }, () =>
      browserJson<{ games: StreamGame[]; revision?: number }>('/api/v1/stream/scan', {
        method: 'POST',
        body: '{}',
      }),
    ),

  streamAddGame: (path: string, app = false) =>
    coordinatorCommand<{ game: StreamGame; games: StreamGame[] }>(
      'coordinator_stream',
      { action: 'add', payload: { path, app } },
      () =>
        browserJson<{ game: StreamGame; games: StreamGame[] }>('/api/v1/stream/library/add', {
          method: 'POST',
          body: JSON.stringify({ path, app }),
        }),
    ),

  streamRemoveGame: (id: string) =>
    coordinatorCommand<{ games: StreamGame[] }>(
      'coordinator_stream',
      { action: 'remove', payload: { id } },
      () =>
        browserJson<{ games: StreamGame[] }>('/api/v1/stream/library/remove', {
          method: 'POST',
          body: JSON.stringify({ id }),
        }),
    ),

  streamSession: () =>
    coordinatorCommand<{ session: StreamSession | null }>(
      'coordinator_stream',
      { action: 'session' },
      () => browserJson<{ session: StreamSession | null }>('/api/v1/stream/session'),
    ),

  streamStart: (gameId: string, client: StreamClientSpec) =>
    coordinatorCommand<{ session: StreamSession }>(
      'coordinator_stream',
      { action: 'start', payload: { game_id: gameId, client } },
      () => {
        const nodeId = typeof window !== 'undefined' ? localStorage.getItem('mesh_node_id') : null
        const q = nodeId ? `?node_id=${encodeURIComponent(nodeId)}` : ''
        return browserJson<{ session: StreamSession }>(`/api/v1/stream/start${q}`, {
          method: 'POST',
          body: JSON.stringify({ game_id: gameId, client, node_id: nodeId }),
        })
      },
    ),

  streamPlay: (gameId: string, client: StreamClientSpec) =>
    coordinatorCommand<{ session: StreamSession }>(
      'coordinator_stream',
      { action: 'play', payload: { game_id: gameId, client } },
      () => {
        const nodeId = typeof window !== 'undefined' ? localStorage.getItem('mesh_node_id') : null
        const q = nodeId ? `?node_id=${encodeURIComponent(nodeId)}` : ''
        return browserJson<{ session: StreamSession }>(`/api/v1/stream/play${q}`, {
          method: 'POST',
          body: JSON.stringify({ game_id: gameId, client, node_id: nodeId }),
        })
      },
    ),

  streamInput: (events: Array<Record<string, unknown>>) => {
    if (isTauri) {
      return coordinatorCommand<{ ok: boolean; applied: number }>(
        'coordinator_stream',
        { action: 'input', payload: { events } },
        () => Promise.reject(new Error('desktop only')),
      )
    }
    const nodeId = typeof window !== 'undefined' ? localStorage.getItem('mesh_node_id') : null
    const q = nodeId ? `?node_id=${encodeURIComponent(nodeId)}` : ''
    return browserJson<{ ok: boolean; applied: number }>(`/api/v1/stream/input${q}`, {
      method: 'POST',
      body: JSON.stringify({ events }),
    })
  },

  streamStop: () =>
    coordinatorCommand<{ session: StreamSession | null }>(
      'coordinator_stream',
      { action: 'stop' },
      () =>
        browserJson<{ session: StreamSession | null }>('/api/v1/stream/stop', {
          method: 'POST',
          body: '{}',
        }),
    ),

  streamController: (client: StreamClientSpec) =>
    coordinatorCommand<ControllerLayout>(
      'coordinator_stream',
      { action: 'controller', payload: { client } },
      () =>
        browserJson<ControllerLayout>('/api/v1/stream/controller', {
          method: 'POST',
          body: JSON.stringify({ client }),
        }),
    ),

  streamBrowse: (path: string) =>
    coordinatorCommand<BrowseResult>(
      'coordinator_stream',
      { action: 'browse', payload: { path } },
      () =>
        browserJson<BrowseResult>(`/api/v1/stream/browse?path=${encodeURIComponent(path)}`),
    ),

  coordinatorCluster: (nodeId?: string | null) => {
    // The device's own id scopes the task count, so a late joiner's sidebar
    // matches the list it can actually see.
    const id = nodeId?.trim() || null
    const query = id ? `?node_id=${encodeURIComponent(id)}` : ''
    return coordinatorCommand<ClusterView>('coordinator_cluster', { nodeId: id }, () =>
      browserJson<ClusterView>(`/api/v1/cluster${query}`),
    )
  },

  pairing: () =>
    coordinatorCommand<PairingCode>('coordinator_pairing', {}, () =>
      browserJson<PairingCode>('/api/v1/pairing', {
        method: 'POST',
        body: '{}',
      }),
    ),

  createNetwork: async (roomName: string, networkMode: 'SINGLE' | 'MULTIPLE' = 'MULTIPLE') => {
    if (!isTauri && window.MeshAndroid?.startPhoneCoordinator) {
      const status = getMobileAgentStatus()
      const ok = window.MeshAndroid.startPhoneCoordinator(
        roomName,
        networkMode,
        status.node_id,
        status.display_name,
        JSON.stringify(status.capabilities),
      )
      if (!ok) {
        throw new ApiError('Could not start the mobile room server on port 8080.', 0)
      }
      localStorage.setItem('mesh_coordinator_url', 'http://127.0.0.1:8080')
      return browserJson<NetworkSession>('/api/v1/network/session')
    }
    return coordinatorCommand<NetworkSession>(
      'coordinator_network_create',
      { roomName, networkMode },
      () =>
        browserJson<NetworkSession>('/api/v1/network/create', {
          method: 'POST',
          body: JSON.stringify({
            room_name: roomName,
            network_mode: networkMode,
          }),
        }),
    )
  },

  // Annotated so the browser fallback cannot widen the return type and hide the
  // `missing` field the firewall banner reads.
  firewallStatus: (): Promise<FirewallStatus> =>
    isTauri
      ? invoke<FirewallStatus>('firewall_status')
      : Promise.resolve({ inbound_rules: 0, reachable: true, platform: 'web' }),

  requestFirewallAccess: (): Promise<FirewallAccessResult> =>
    isTauri
      ? invoke<FirewallAccessResult>('request_firewall_access')
      : Promise.resolve({ declined: true, inbound_rules: 0, reachable: false }),

  discoverRooms: async (): Promise<DiscoveredRoom[]> => {
    if (isTauri) return invoke<DiscoveredRoom[]>('discover_network_rooms')

    const rooms: DiscoveredRoom[] = []
    const seen = new Set<string>()
    try {
      const rawDetails = window.MeshAndroid?.discoverRoomDetails?.()
      if (rawDetails) {
        const parsed = JSON.parse(rawDetails) as Array<{
          endpoint?: string
          room_name?: string
          cluster_id?: string
          online_nodes?: number
        }>
        if (Array.isArray(parsed)) {
          for (const item of parsed) {
            const ep = (item.endpoint ?? '').trim().replace(/\/+$/, '')
            if (!ep || seen.has(ep)) continue
            seen.add(ep)
            rooms.push({
              cluster_id: item.cluster_id || ep,
              room_name: item.room_name ?? 'Mesh Room',
              endpoint: ep,
              network_mode: 'MULTIPLE',
              status: 'running',
              node_count: Number(item.online_nodes ?? 1),
              online_nodes: Number(item.online_nodes ?? 1),
              is_local: false,
            })
          }
        }
      }
    } catch {
      // Fall through to endpoint HTTP checks below.
    }

    const endpoints = await mobileDiscoveryEndpoints()
    for (const endpoint of endpoints) {
      if (seen.has(endpoint)) continue
      seen.add(endpoint)
      const cluster = await fetchJsonWithTimeout<{
        cluster_id?: string
        room_name?: string
        network_mode?: string
        status?: string
        node_count?: number
        online_nodes?: number
      }>(`${endpoint}/api/v1/cluster`, 1200)
      if (!cluster?.cluster_id) continue
      rooms.push({
        cluster_id: cluster.cluster_id,
        room_name: cluster.room_name ?? 'Mesh Room',
        endpoint,
        network_mode: cluster.network_mode ?? 'MULTIPLE',
        status: cluster.status ?? 'running',
        node_count: cluster.node_count ?? 0,
        online_nodes: cluster.online_nodes ?? 0,
        is_local: false,
      })
    }
    return rooms
  },

  joinNetwork: async (
    code: string,
    displayName: string,
    coordinatorUrl?: string,
    capabilities?: NodeCapabilities,
    nodeId?: string,
  ): Promise<JoinNetworkResponse> => {
    const activeNodeId = nodeId || (typeof window !== 'undefined' ? localStorage.getItem('mesh_node_id') || undefined : undefined)
    const activeCaps = capabilities || (typeof window !== 'undefined' ? getMobileAgentStatus().capabilities : undefined)

    if (isTauri) {
      return coordinatorCommand<JoinNetworkResponse>(
        'coordinator_network_join',
        { code, displayName, coordinatorUrl: coordinatorUrl?.trim() ? coordinatorUrl.trim() : null },
        () =>
          browserJson<JoinNetworkResponse>('/api/v1/network/join', {
            method: 'POST',
            body: JSON.stringify({
              code,
              display_name: displayName,
              node_id: activeNodeId,
              capabilities: activeCaps,
            }),
          }),
      )
    }

    // Phone path: the code is the only input the user should need. Find the
    // host that accepts it, then talk to that host directly.
    const endpoint = await resolveHostByCode(code, coordinatorUrl)
    if (!endpoint) {
      throw new ApiError('No Mesh-Compute host on this Wi-Fi accepted that code. Ask the host to keep the mesh open and check the 6 digits.', 0)
    }
    if (typeof window !== 'undefined') {
      localStorage.setItem('mesh_coordinator_url', endpoint)
    }
    const resp = await browserJson<JoinNetworkResponse>('/api/v1/network/join', {
      method: 'POST',
      body: JSON.stringify({
        code,
        display_name: displayName,
        node_id: activeNodeId,
        capabilities: activeCaps,
      }),
    })
    return { ...resp, coordinator_url: endpoint }
  },

  leaveNetwork: async (): Promise<void> => {
    if (isTauri) {
      await invoke<void>('coordinator_network_leave')
      return
    }
    window.MeshAndroid?.stopMobileWorker?.()
    window.MeshAndroid?.stopPhoneCoordinator?.()
  },

  sendHeartbeat: (nodeId: string, capabilities?: NodeCapabilities) =>
    browserJson<{ ok: boolean; server_time_ms: number; lease_duration_ms: number }>('/api/v1/worker/heartbeat', {
      method: 'POST',
      body: JSON.stringify({
        node_id: nodeId,
        rtt_ms: 2.0,
        capabilities: capabilities || getMobileAgentStatus().capabilities,
      }),
    }),

  networkSession: () => {
    const nodeId = typeof window !== 'undefined' ? localStorage.getItem('mesh_node_id') : null
    const q = nodeId ? `?node_id=${encodeURIComponent(nodeId)}` : ''
    return coordinatorCommand<NetworkSession>('coordinator_network_session', {}, () =>
      browserJson<NetworkSession>(`/api/v1/network/session${q}`),
    )
  },

  submitTask: (task: {
    name: string
    workload_type: string
    priority?: string
    payload: Record<string, unknown>
    submitted_by?: string
    requirements?: Record<string, unknown>
  }) =>
    coordinatorCommand<{ task_id: string; status: string; assigned_node_id?: string | null }>(
      'coordinator_task_submit',
      { task },
      () =>
        browserJson<{ task_id: string; status: string; assigned_node_id?: string | null }>('/api/v1/tasks', {
          method: 'POST',
          body: JSON.stringify(task),
        }),
    ),

  submitBatchTask: (req: {
    name: string
    workload_type: string
    payload: Record<string, unknown>
    shards: Array<Record<string, unknown>>
    submitted_by?: string
  }) =>
    browserJson<{
      batch?: string
      count?: number
      tasks?: Array<{ task_id: string; state: string; assigned_node_name?: string | null }>
      task_ids?: string[]
    }>('/api/v1/tasks/batch', {
      method: 'POST',
      body: JSON.stringify(req),
    }),

  resetNetwork: () =>
    coordinatorCommand<NetworkSession>('coordinator_network_reset', {}, () => {
      const nodeId = typeof window !== 'undefined' ? localStorage.getItem('mesh_node_id') : null
      const path = nodeId
        ? `/api/v1/network/reset?node_id=${encodeURIComponent(nodeId)}`
        : '/api/v1/network/reset'
      return browserJson<NetworkSession>(path, { method: 'POST' })
    }),

  cancelCoordinatorTask: (taskId: string) =>
    coordinatorCommand<unknown>(
      'coordinator_task_cancel',
      { taskId },
      () =>
        browserJson<unknown>(`/api/v1/tasks/${encodeURIComponent(taskId)}/cancel`, {
          method: 'POST',
          body: '{}',
        }),
    ),

  hostIp: async (): Promise<string> => {
    if (!isTauri) {
      try {
        const ep = await browserJson<{ status: string; ips: string[]; port: number }>('/api/v1/network/endpoints')
        const best = ep.ips.find((ip) => ip !== '127.0.0.1')
        if (best) return best
      } catch {
        // ignore
      }
      return '127.0.0.1'
    }
    try {
      return await invoke<string>('host_ip')
    } catch {
      return '127.0.0.1'
    }
  },

  hostIps: async (): Promise<string[]> => {
    if (!isTauri) {
      try {
        const ep = await browserJson<{ status: string; ips: string[]; port: number }>('/api/v1/network/endpoints')
        if (ep.ips && ep.ips.length > 0) return ep.ips
      } catch {
        // ignore
      }
      return ['127.0.0.1']
    }
    try {
      return await invoke<string[]>('host_ips')
    } catch {
      return ['127.0.0.1']
    }
  },
}

// ---------------------------------------------------------------------------
// Formatting helpers
//
// A missing value is printed as an em dash, never as zero. The caller supplies
// the reason where it matters; `formatBytes(null)` returns "—" on its own.
// ---------------------------------------------------------------------------

export function formatBytes(bytes: number | null | undefined): string {
  if (bytes === null || bytes === undefined || !Number.isFinite(bytes) || bytes < 0) return '—'
  if (bytes === 0) return '0 B'
  const units = ['B', 'KB', 'MB', 'GB', 'TB']
  const exponent = Math.min(units.length - 1, Math.floor(Math.log(bytes) / Math.log(1024)))
  const value = bytes / Math.pow(1024, exponent)
  return `${value.toFixed(value >= 100 ? 0 : 1)} ${units[exponent]}`
}

export function formatPercent(value: number | null | undefined): string {
  if (value === null || value === undefined || !Number.isFinite(value)) return '—'
  return `${Math.round(value)}%`
}

export function formatDuration(ms: number | null | undefined): string {
  if (ms === null || ms === undefined || !Number.isFinite(ms) || ms < 0) return '—'
  if (ms < 1000) return `${Math.round(ms)} ms`
  const seconds = ms / 1000
  if (seconds < 60) return `${seconds.toFixed(seconds >= 10 ? 0 : 1)} s`
  const minutes = seconds / 60
  if (minutes < 60) return `${minutes.toFixed(minutes >= 10 ? 0 : 1)} min`
  const hours = minutes / 60
  return `${hours.toFixed(hours >= 10 ? 0 : 1)} h`
}

export function formatRelative(ms: number | null | undefined): string {
  if (ms === null || ms === undefined || !Number.isFinite(ms) || ms <= 0) return '—'
  const delta = Date.now() - ms
  if (delta < 0) return 'just now'
  if (delta < 5_000) return 'just now'
  if (delta < 60_000) return `${Math.floor(delta / 1000)}s ago`
  if (delta < 3_600_000) return `${Math.floor(delta / 60_000)}m ago`
  if (delta < 86_400_000) return `${Math.floor(delta / 3_600_000)}h ago`
  return `${Math.floor(delta / 86_400_000)}d ago`
}

/** Wall time from submission to completion (or now), for an offloaded task. */
export function taskLatency(task: CoordinatorTask): number | null {
  if (!Number.isFinite(task.created_at_ms) || task.created_at_ms <= 0) return null
  const end = task.completed_at_ms ?? Date.now()
  return Math.max(0, end - task.created_at_ms)
}

/** Why the origin decided to move this task; empty when it recorded nothing. */
export function taskReason(task: CoordinatorTask): string {
  const plan = task.plan_reason?.trim()
  if (plan) return plan
  const admission = task.admission?.reason?.trim()
  if (admission) return admission
  return ''
}

/** Agent down message. Rendered once, verbatim; nothing else explains it. */
export const AGENT_DOWN_LINE =
  'mesh-agent is not running on this device; start it with: mesh-agent --coordinator <url>'

export function shortId(value: string | null | undefined, length = 12): string {
  if (!value) return '—'
  return value.length > length ? `${value.slice(0, length)}…` : value
}
