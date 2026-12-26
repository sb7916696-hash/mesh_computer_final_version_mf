import { useEffect, useState } from 'react'
import { api, type AppRecord, type AppRule, type Moving } from '../services/api'
import { Panel, PanelHead } from './ui'

const CHOICES: { value: AppRule; label: string }[] = [
  { value: 'auto', label: 'Automatic' },
  { value: 'allow', label: 'Allow moving' },
  { value: 'always', label: 'Always move' },
  { value: 'never', label: 'Never move' },
]

/** Programs the agent has seen using real memory, and the user's choice for each. */
export default function AppsPanel() {
  const [apps, setApps] = useState<AppRecord[]>([])
  const [error, setError] = useState<string | null>(null)

  useEffect(() => {
    let live = true
    const load = () =>
      api
        .agentApps()
        .then((list) => {
          if (live) {
            setApps(list)
            setError(null)
          }
        })
        .catch((e: unknown) => live && setError(e instanceof Error ? e.message : String(e)))
    load()
    const timer = setInterval(load, 5000)
    return () => {
      live = false
      clearInterval(timer)
    }
  }, [])

  const [split, setSplit] = useState(false)
  const [managed, setManaged] = useState<string[]>([])
  const [dry, setDry] = useState(false)
  const [moving, setMoving] = useState<Moving | null>(null)
  const fail = (e: unknown) => setError(e instanceof Error ? e.message : String(e))
  useEffect(() => {
    api.llamaSplit().then(setSplit).catch(() => {})
    api.launchManaged().then(setManaged).catch(() => {})
    api.dryRun().then(setDry).catch(() => {})
    api.moving().then(setMoving).catch(() => {})
  }, [])

  const choose = (name: string, rule: AppRule) =>
    api
      .agentAppRule(name, rule)
      .then(setApps)
      .catch((e: unknown) => setError(e instanceof Error ? e.message : String(e)))

  return (
    <Panel>
      <PanelHead
        title="Apps"
        detail="What Mesh may send to another laptop. Programs do not need to be installed there. The original waits here, paused, and carries on if the move does not work. Only a program that is just starting is moved, never one already open."
      />
      <div className="space-y-2 px-4 py-4 text-[12px]">
        <p style={{ color: 'var(--ink-3)' }}>
          For AI apps, set the server address to <span className="mono">http://127.0.0.1:11500</span> (OpenAI and Ollama
          compatible). The mesh then picks the device.
        </p>
        <label className="flex items-center gap-2">
          <input
            type="checkbox"
            checked={moving?.everything ?? false}
            disabled={!moving}
            onChange={(e) => moving && api.moving({ ...moving, everything: e.target.checked }).then(setMoving).catch(fail)}
          />
          Move everything I start when this laptop is busy (off: only known kinds, such as scripts and renders)
        </label>
        <label className="flex items-center gap-2">
          <input
            type="checkbox"
            checked={moving?.when_idle ?? false}
            disabled={!moving}
            onChange={(e) => moving && api.moving({ ...moving, when_idle: e.target.checked }).then(setMoving).catch(fail)}
          />
          Also when this laptop is not busy, if another one has time
        </label>
        <label className="flex items-center gap-2">
          <input
            type="checkbox"
            checked={split}
            onChange={(e) => api.llamaSplit(e.target.checked).then(setSplit).catch(fail)}
          />
          Split llama.cpp across the room (new terminals only; takes a few seconds)
        </label>
        <label className="flex items-center gap-2">
          <input type="checkbox" checked={dry} onChange={(e) => api.dryRun(e.target.checked).then(setDry).catch(fail)} />
          Practice mode: decide and log only, always run here
        </label>
        <div className="flex flex-wrap items-center gap-3">
          <span>Decide before it starts:</span>
          {['python.exe', 'node.exe', 'ffmpeg.exe', 'blender.exe'].map((exe) => (
            <label key={exe} className="flex items-center gap-1">
              <input
                type="checkbox"
                checked={managed.includes(exe)}
                onChange={(e) =>
                  api
                    .setLaunchManaged(exe, e.target.checked)
                    .then(api.launchManaged)
                    .then(setManaged)
                    .catch(fail)
                }
              />
              {exe}
            </label>
          ))}
        </div>
        {error && <p style={{ color: 'var(--ink)' }}>{error}</p>}
        {apps.length === 0 && !error && (
          <p style={{ color: 'var(--ink-3)' }}>Nothing heavy has been seen yet.</p>
        )}
        {apps.slice(0, 15).map((app) => (
          <div key={app.name} className="flex items-center justify-between gap-3">
            <span className="mono truncate" style={{ color: 'var(--ink)' }} title={app.name}>
              {app.name}
            </span>
            <div className="flex items-center gap-3">
              <span style={{ color: 'var(--ink-3)' }}>
                {app.peak_memory_bytes > 0 ? `${(app.peak_memory_bytes / 1024 ** 3).toFixed(1)} GiB` : ''}
                {app.runs > 0 ? `, ${app.runs} runs of ${Math.round(app.avg_duration_s)}s` : ''}
              </span>
              <select
                className="input"
                aria-label={`Moving ${app.name}`}
                value={app.rule}
                onChange={(e) => choose(app.name, e.target.value as AppRule)}
              >
                {CHOICES.map((c) => (
                  <option key={c.value} value={c.value}>
                    {c.label}
                  </option>
                ))}
              </select>
            </div>
          </div>
        ))}
      </div>
    </Panel>
  )
}
