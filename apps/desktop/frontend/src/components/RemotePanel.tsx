import { useEffect, useState } from 'react'
import { api, type RemoteJob } from '../services/api'
import { Panel, PanelHead } from './ui'

/** Send a folder and a command to another laptop; with a port, host it there. */
export default function RemotePanel() {
  const [folder, setFolder] = useState('')
  const [command, setCommand] = useState('')
  const [port, setPort] = useState('')
  const [share, setShare] = useState(false)
  const [jobs, setJobs] = useState<RemoteJob[]>([])
  const [error, setError] = useState<string | null>(null)
  const fail = (e: unknown) => setError(e instanceof Error ? e.message : String(e))

  useEffect(() => {
    const load = () => api.remoteJobs().then(setJobs).catch(() => {})
    load()
    const timer = setInterval(load, 3000)
    return () => clearInterval(timer)
  }, [])

  const start = () => {
    // Quoted parts stay together.
    const [program = '', ...args] = (command.match(/"[^"]*"|\S+/g) ?? []).map((w) => w.replace(/"/g, ''))
    setError(null)
    api
      .remoteStart({ folder, program, args, port: port && !share ? Number(port) : undefined, share })
      .then((job) => setJobs((list) => [job, ...list]))
      .catch(fail)
  }

  return (
    <Panel>
      <PanelHead
        title="Run on another laptop"
        detail="Runs any program from this laptop on another one, including apps with windows, which open here. It does not need to be installed there, and results are saved here. For an app, give its full path. For a website or API, enter its port (8000 to 8999) and make it listen on 0.0.0.0."
      />
      <div className="space-y-2 px-4 py-4 text-[12px]">
        <div className="flex flex-wrap gap-2">
          <input className="input flex-1" aria-label="Folder" placeholder="Folder, e.g. D:\my-site" value={folder} onChange={(e) => setFolder(e.target.value)} />
          <input className="input flex-1" aria-label="Command" placeholder="Program, e.g. python app.py" value={command} onChange={(e) => setCommand(e.target.value)} />
          <input className="input w-24" aria-label="Port" placeholder="Port" inputMode="numeric" value={port} onChange={(e) => setPort(e.target.value.replace(/\D/g, ''))} />
          <button type="button" className="btn-primary btn-sm" disabled={!folder || !command} onClick={start}>
            {share ? 'Share it' : 'Run there'}
          </button>
        </div>
        <label className="flex items-center gap-2">
          <input type="checkbox" checked={share} onChange={(e) => setShare(e.target.checked)} />
          Share one Python script across all laptops, for scripts that use a process pool
        </label>
        {error && <p style={{ color: 'var(--ink)' }}>{error}</p>}
        {jobs.map((job) => (
          <div key={job.id} className="space-y-1">
            <div className="flex items-center justify-between gap-3">
              <span className="mono truncate" style={{ color: 'var(--ink)' }}>{job.command}</span>
              <span style={{ color: 'var(--ink-3)' }}>
                {job.state}
                {job.device ? ` on ${job.device}` : ''}
                {job.port && job.state === 'running' ? ` at http://127.0.0.1:${job.port}` : ''}
              </span>
              {job.window && (
                <button type="button" className="btn-secondary btn-sm" onClick={() => api.remoteDo(job.id, 'window').catch(fail)}>
                  Open window
                </button>
              )}
              {(job.state === 'running' || job.state === 'starting' || job.state === 'pending') && (
                <button type="button" className="btn-quiet btn-sm" onClick={() => api.remoteDo(job.id, 'stop').catch(fail)}>
                  Stop
                </button>
              )}
            </div>
            {job.output && <pre className="mono max-h-32 overflow-auto whitespace-pre-wrap">{job.output}</pre>}
          </div>
        ))}
      </div>
    </Panel>
  )
}
