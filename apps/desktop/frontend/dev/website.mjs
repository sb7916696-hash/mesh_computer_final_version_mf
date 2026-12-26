// Mesh as a website on this laptop, for testing without an installer.
//
// `npm run dev` serves the app's own pages at http://127.0.0.1:5173 and answers
// the calls that the desktop shell (src-tauri/src/lib.rs) answers in the
// installed app. If Mesh is not running, it also starts the engine from
// target/release. Only used by the development server, never in a build.
//
// It also serves one small page at http://<this laptop>:8090 for both laptops. That
// address shows who is connected and runs one fixed test; the calls that control
// this laptop are not on it.

import { spawn } from 'node:child_process'
import { copyFileSync, existsSync, mkdirSync, openSync, readFileSync, statSync, writeFileSync } from 'node:fs'
import http from 'node:http'
import net from 'node:net'
import os from 'node:os'
import path from 'node:path'
import { fileURLToPath } from 'node:url'

const ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '../../../..')
const SHELL_DIR = path.join(process.env.APPDATA ?? os.homedir(), 'com.meshcompute.app')
const DEFAULTS = {
  coordinator_url: 'http://127.0.0.1:8080',
  agent_port: 9797,
  data_dir: '',
  conflict_policy: 'refuse',
  notification_channel: '',
  reserve_cpu_percent: 25,
  reserve_memory_bytes: 2 * 1024 ** 3,
  reserve_vram_bytes: 512 * 1024 ** 2,
  network_role: 'ADMIN',
  display_name: os.hostname(),
  accept_remote_work: true,
  allow_on_battery: true,
  max_concurrent_tasks: 4,
}

const readJson = (file) => {
  try {
    return JSON.parse(readFileSync(file, 'utf8'))
  } catch {
    return {}
  }
}
const settings = () => ({ ...DEFAULTS, ...readJson(path.join(SHELL_DIR, 'settings.json')) })
const dataDir = (s = settings()) => process.env.MESH_AGENT_DATA_DIR || s.data_dir || path.join(os.homedir(), '.mesh')
const identity = () => readJson(path.join(dataDir(), 'identity.json'))
const isLocal = (url) => /127\.0\.0\.1|localhost|::1/i.test(url)
const wait = (ms) => new Promise((done) => setTimeout(done, ms))

function settingsView() {
  const s = settings()
  const session = existsSync(path.join(SHELL_DIR, 'session.token'))
  return {
    ...s,
    resolved_data_dir: dataDir(s),
    identity_path: path.join(dataDir(s), 'identity.json'),
    identity_present: Boolean(identity().node_id),
    settings_path: path.join(SHELL_DIR, 'settings.json'),
    session_token_present: session,
    session_token_source: session ? 'file' : 'none',
  }
}

// --- calls to the engine -------------------------------------------------------

async function send(method, url, token, body) {
  let response
  try {
    response = await fetch(url, {
      method,
      headers: {
        Accept: 'application/json',
        ...(token ? { Authorization: `Bearer ${token}` } : {}),
        ...(body === undefined ? {} : { 'Content-Type': 'application/json' }),
      },
      body: body === undefined ? undefined : JSON.stringify(body),
    })
  } catch (error) {
    return { ok: false, status: 0, body: null, error: `cannot reach ${url}: ${error.cause?.message ?? error}`, unauthorized: false }
  }
  const { status, ok } = response
  const text = await response.text()
  let parsed = null
  try {
    parsed = JSON.parse(text)
  } catch {
    // Not every answer has a body.
  }
  const error = ok ? null : (parsed?.error ?? (text.trim().slice(0, 400) || `the service returned HTTP ${status}`))
  return { ok, status, body: ok ? parsed : null, error, unauthorized: status === 401 }
}

const agent = (to, body, method = body === undefined ? 'GET' : 'POST') =>
  send(method, `http://127.0.0.1:${settings().agent_port}${to}`, identity().control_token, body)

function room(to, body) {
  let token
  try {
    token = readFileSync(path.join(SHELL_DIR, 'session.token'), 'utf8').split('\n')[0].trim()
  } catch {
    // A laptop's own room needs none.
  }
  return send(body === undefined ? 'GET' : 'POST', settings().coordinator_url + to, token, body)
}

const withNode = (to, id) => (id ? `${to}${to.includes('?') ? '&' : '?'}node_id=${encodeURIComponent(id)}` : to)
const optional = (value) => value ?? undefined
const onOff = (on) => (on === undefined || on === null ? undefined : { on })

const STREAM = {
  probe: () => ['probe'],
  summary: () => ['summary'],
  library: () => ['library'],
  session: () => ['session'],
  scan: () => ['scan', {}],
  add: (p) => ['library/add', p],
  remove: (p) => ['library/remove', p],
  start: (p) => ['start', p],
  play: (p) => ['play', p],
  input: (p) => ['input', p],
  stop: () => ['stop', {}],
  controller: (p) => ['controller', p],
  browse: (p) => [`browse?path=${encodeURIComponent(p?.path ?? '')}`],
}

const CALLS = {
  settings_load: settingsView,
  settings_save: async ({ settings: wish }) => {
    const before = settings()
    const next = Object.fromEntries(Object.keys(DEFAULTS).map((k) => [k, wish[k] ?? before[k]]))
    mkdirSync(SHELL_DIR, { recursive: true })
    writeFileSync(path.join(SHELL_DIR, 'settings.json'), JSON.stringify(next, null, 2))
    await agent(
      '/v1/policy',
      {
        reserve_cpu_percent: next.reserve_cpu_percent,
        reserve_memory_bytes: next.reserve_memory_bytes,
        reserve_vram_bytes: next.reserve_vram_bytes,
        accept_remote_work: next.accept_remote_work,
        allow_on_battery: next.allow_on_battery,
        max_concurrent_tasks: next.max_concurrent_tasks,
      },
      'PUT',
    )
    return settingsView()
  },
  // The control token stays on this side.
  agent_identity: () => ({
    data_dir: dataDir(),
    identity_path: path.join(dataDir(), 'identity.json'),
    node_id: identity().node_id ?? null,
    token: null,
    error: identity().node_id ? null : 'no identity yet',
  }),
  agent_status: () => agent('/v1/status'),
  agent_tasks: () => agent('/v1/tasks'),
  agent_cancel: ({ taskId }) => agent(`/v1/tasks/${encodeURIComponent(taskId)}/cancel`, {}),
  agent_remote: ({ request }) => agent('/v1/remote', optional(request)),
  agent_remote_do: ({ id, action }) =>
    agent(`/v1/remote/${encodeURIComponent(id)}/${action === 'window' ? 'window' : 'stop'}`, {}),
  agent_llama_split: ({ on }) => agent('/v1/llama-split', onOff(on)),
  agent_moving: ({ wish }) => agent('/v1/moving', optional(wish)),
  agent_dry_run: ({ on }) => agent('/v1/dry-run', onOff(on)),
  agent_apps: () => agent('/v1/apps'),
  agent_app_rule: ({ name, rule }) => agent('/v1/apps', { name, rule }),
  agent_pause: ({ reason }) => agent('/v1/pause', reason ? { reason } : {}),
  agent_resume: ({ reason }) => agent('/v1/resume', reason ? { reason } : {}),
  agent_panic: ({ reason }) => agent('/v1/panic', reason ? { reason } : {}),
  blocked_devices: ({ nodeId, blocked }) =>
    room('/api/v1/blocked', nodeId ? { node_id: nodeId, blocked: blocked ?? true } : undefined),
  coordinator_tasks: ({ nodeId }) => room(withNode('/api/v1/tasks', nodeId)),
  coordinator_nodes: () => room('/api/v1/nodes'),
  coordinator_cluster: ({ nodeId }) => room(withNode('/api/v1/cluster', nodeId)),
  coordinator_pairing: () => room('/api/v1/pairing', {}),
  coordinator_task_submit: ({ task }) => room('/api/v1/tasks', task),
  coordinator_task_cancel: ({ taskId }) => room(`/api/v1/tasks/${encodeURIComponent(taskId)}/cancel`, {}),
  coordinator_network_session: async () => {
    const s = settings()
    const member = s.network_role === 'WORKER' || !isLocal(s.coordinator_url)
    const reply = await room(withNode('/api/v1/network/session', member && identity().node_id))
    if (reply.ok && member && reply.body) {
      Object.assign(reply.body, { is_admin: false, role: 'MEMBER' })
      delete reply.body.pairing_code
    }
    return reply
  },
  coordinator_stream: ({ action, payload }) => {
    const [to, body] = STREAM[action](payload ?? {})
    return room(withNode(`/api/v1/stream/${to}`, identity().node_id), body)
  },
  launch_managed: () => [],
  firewall_status: () => ({ inbound_rules: 0, reachable: true, platform: 'web' }),
  host_ips: hostIps,
  host_ip: () => hostIps()[0],
}

function hostIps() {
  const found = Object.values(os.networkInterfaces())
    .flat()
    .filter((a) => a.family === 'IPv4' && !a.internal && !a.address.startsWith('169.254.'))
    .map((a) => a.address)
  return found.length ? found : ['127.0.0.1']
}

// --- the engine ------------------------------------------------------------------

const busy = (port) =>
  new Promise((done) => {
    const socket = net.connect({ host: '127.0.0.1', port, timeout: 500 })
    const end = (answer) => () => {
      socket.destroy()
      done(answer)
    }
    socket.once('connect', end(true)).once('error', end(false)).once('timeout', end(false))
  })

/** Start the engine from the last release build, unless Mesh is running. */
async function startEngine(log) {
  const s = settings()
  if ((await busy(8080)) || (await busy(s.agent_port))) {
    log('Mesh is already running, so the website uses that engine')
    return []
  }
  // Copies, so that a new build can replace the originals while this runs.
  const run = path.join(ROOT, 'target', 'website')
  mkdirSync(path.join(run, 'python'), { recursive: true })
  for (const name of ['mesh-daemon', 'mesh-agent', 'mesh-launch', 'mesh-guest']) {
    // Whichever was built last: a quick test build or the finished one.
    const built = ['release', 'debug'].map((kind) => path.join(ROOT, 'target', kind, `${name}.exe`)).filter(existsSync)
    built.sort((x, y) => statSync(y).mtimeMs - statSync(x).mtimeMs)
    copyFileSync(built[0], path.join(run, `${name}.exe`))
  }
  copyFileSync(path.join(ROOT, 'python', 'mesh.py'), path.join(run, 'python', 'mesh.py'))

  const own = path.join(dataDir(s), 'coordinator')
  mkdirSync(own, { recursive: true })
  const start = (name, args, cwd, logFile) => {
    const out = openSync(logFile, 'a')
    const child = spawn(path.join(run, `${name}.exe`), args, { cwd, stdio: ['ignore', out, out], windowsHide: true })
    child.on('exit', (code) => log(`${name} stopped (${code})`))
    return child
  }
  const daemon = start(
    'mesh-daemon',
    ['--coordinator', '--port', '8080', '--no-local-worker', '--db', path.join(own, 'mesh.db')],
    own,
    path.join(own, 'daemon.log'),
  )
  for (let i = 0; i < 40 && !(await busy(8080)); i++) await wait(250)
  const member = s.network_role === 'WORKER' && !isLocal(s.coordinator_url)
  const helper = start(
    'mesh-agent',
    [
      '--coordinator', member ? s.coordinator_url : DEFAULTS.coordinator_url,
      '--name', s.display_name,
      '--control-port', String(s.agent_port),
      ...(s.accept_remote_work ? [] : ['--no-donation']),
      ...(s.allow_on_battery ? ['--allow-on-battery'] : []),
    ],
    run,
    path.join(dataDir(s), 'agent.log'),
  )
  log('started the engine from the newest build')
  return [daemon, helper]
}

// --- the test page, for both laptops --------------------------------------------------

const TEST_PORT = 8090
let test = null // the shared test's job on this laptop

const plain = (address) => (address ?? '').replace('::ffff:', '')
const addressOf = (node) => (node.rpc_endpoint ?? '').split(':')[0]
const isHere = (address) => address === '127.0.0.1' || hostIps().includes(address)

async function state(from) {
  const [nodes, tasks, jobs] = await Promise.all([room('/api/v1/nodes'), room('/api/v1/tasks'), agent('/v1/remote')])
  if (!nodes.ok) throw new Error(nodes.error)
  const laptops = nodes.body.map((n) => ({
    name: n.display_name,
    online: n.status === 'online',
    you: n.node_id === identity().node_id ? isHere(from) : addressOf(n) === from,
  }))
  const names = new Map(nodes.body.map((n) => [n.node_id, n.display_name]))
  const job = test && (jobs.body ?? []).find((j) => j.id === test)
  // The code lets a laptop in, so only this laptop's own screen shows it.
  const session = laptops.length < 2 && isHere(from) ? await CALLS.coordinator_network_session() : null
  return {
    laptops,
    code: session?.body?.pairing_code?.code ?? null,
    test: job ? { running: job.state === 'running', output: job.output || job.state } : null,
    tasks: (tasks.body ?? []).slice(0, 8).map((t) => ({
      name: String(t.name ?? t.task_id),
      where: names.get(t.assigned_node_id) ?? t.assigned_node_name ?? (t.assigned_node_id ? 'A laptop that has left' : 'Not placed'),
      result: String(t.state ?? '').toLowerCase(),
    })),
  }
}

/** Always the same test: nothing about it can be chosen from the page. */
async function runTest(from) {
  const nodes = await room('/api/v1/nodes')
  if (!isHere(from) && !(nodes.body ?? []).some((n) => addressOf(n) === from)) {
    return [403, { error: 'Connect this laptop to the room first.' }]
  }
  const jobs = await agent('/v1/remote')
  if (test && (jobs.body ?? []).some((j) => j.id === test && j.state === 'running')) return [200, {}]
  const reply = await agent('/v1/remote', {
    folder: path.join(ROOT, 'testing'),
    program: 'python',
    args: ['8_share_one_job.py'],
    share: true,
  })
  if (!reply.ok) return [500, { error: reply.error }]
  test = reply.body.id
  return [200, {}]
}

async function testPage(request, response) {
  const json = (status, value) => {
    response.writeHead(status, { 'Content-Type': 'application/json', 'Cache-Control': 'no-store' })
    response.end(JSON.stringify(value))
  }
  const from = plain(request.socket.remoteAddress)
  // By address only: a name could be another site's, pointed at this laptop.
  const host = request.headers.host
  if (host !== `127.0.0.1:${TEST_PORT}` && !hostIps().some((ip) => host === `${ip}:${TEST_PORT}`)) return json(403, {})
  if (request.method === 'GET' && request.url === '/') {
    response.writeHead(200, { 'Content-Type': 'text/html; charset=utf-8', 'Cache-Control': 'no-store' })
    return response.end(readFileSync(path.join(path.dirname(fileURLToPath(import.meta.url)), 'test-page.html')))
  }
  if (request.method === 'GET' && request.url === '/state') return json(200, await state(from))
  if (request.method === 'POST' && request.url === '/run') {
    if (!request.headers['x-mesh-page'] || request.headers.origin !== `http://${host}`) return json(403, { error: 'only for the test page' })
    return json(...(await runTest(from)))
  }
  return json(404, {})
}

// --- the development server --------------------------------------------------------

// The pages believe they are in the desktop app, so nothing in them changes.
const BRIDGE = `window.__TAURI_INTERNALS__ = {
  invoke: async (name, args) => {
    if (name === 'open_player') { window.open('#player/' + encodeURIComponent(args.game), '_blank'); return }
    if (name === 'close_player') { window.close(); return }
    const reply = await fetch('/mesh/' + name, {
      method: 'POST', headers: { 'X-Mesh-Page': '1' }, body: JSON.stringify(args ?? {}),
    })
    const value = await reply.json()
    if (!reply.ok) throw value.error
    return value
  },
}`

export default function website() {
  return {
    name: 'mesh-website',
    apply: 'serve',
    async transformIndexHtml() {
      // The app's window remembers being in a room; a new browser does not,
      // and would offer to create another one.
      const session = await CALLS.coordinator_network_session()
      const joined = session.ok && session.body?.cluster?.node_count > 0
      const memory = joined
        ? {
            mesh_network_joined: 'true',
            mesh_network_role: session.body.is_admin ? 'ADMIN' : 'WORKER',
            mesh_room_name: session.body.cluster.room_name,
          }
        : {}
      // A room name is typed by people, so it may not end the script early.
      const safe = JSON.stringify(memory).replace(/</g, '\\u003c')
      const remember = `;Object.entries(${safe}).forEach(([k, v]) => localStorage.setItem(k, v))`
      return [{ tag: 'script', children: BRIDGE + remember, injectTo: 'head-prepend' }]
    },
    configureServer(server) {
      const log = (text) => server.config.logger.info(`mesh: ${text}`)
      const engine = startEngine(log).catch((error) => {
        log(`the engine did not start: ${error.message}`)
        return []
      })
      const stop = () => engine.then((all) => all.forEach((child) => child.kill()))
      server.httpServer?.once('close', stop)

      const page = http.createServer((request, response) => {
        testPage(request, response).catch((error) => {
          response.statusCode = 500
          response.end(JSON.stringify({ error: String(error.message ?? error) }))
        })
      })
      page.on('error', (error) => log(`the test page did not start: ${error.message}`))
      page.listen(TEST_PORT, '0.0.0.0', () => log(`test page for both laptops: http://${hostIps()[0]}:${TEST_PORT}`))
      server.httpServer?.once('close', () => page.close())

      server.middlewares.use('/mesh', async (request, response) => {
        const answer = (status, value) => {
          response.statusCode = status
          response.setHeader('Content-Type', 'application/json')
          response.end(JSON.stringify(value ?? null))
        }
        // These calls can run programs, so only this website's own pages may
        // make them: another site cannot send this header or this host name.
        const own = `127.0.0.1:${server.config.server.port}`
        const from = request.headers.origin
        if (request.method !== 'POST' || !request.headers['x-mesh-page'] || request.headers.host !== own || from !== `http://${own}`) {
          return answer(403, { error: 'only for the Mesh website' })
        }
        const name = request.url.slice(1)
        if (!Object.hasOwn(CALLS, name)) {
          return answer(501, { error: 'This one needs the installed Mesh app.' })
        }
        try {
          let body = ''
          for await (const piece of request) body += piece
          answer(200, await CALLS[name](JSON.parse(body || '{}')))
        } catch (error) {
          answer(500, { error: String(error.message ?? error) })
        }
      })
    },
  }
}
