import { Component, type ErrorInfo, type ReactNode } from 'react'
import { Logo } from './ui'

interface Props {
  children: ReactNode
}

interface State {
  error: Error | null
}

// A render error must never leave the WebView on a blank white surface. The
// boundary shows the real error and offers a reload that keeps the route.
export default class CrashScreen extends Component<Props, State> {
  state: State = { error: null }

  static getDerivedStateFromError(error: Error): State {
    return { error }
  }

  componentDidCatch(error: Error, info: ErrorInfo) {
    console.error('mesh ui crashed', error, info.componentStack)
  }

  render() {
    if (!this.state.error) return this.props.children

    return (
      <div
        className="flex h-full w-full items-center justify-center p-8"
        style={{ background: 'var(--canvas)', color: 'var(--ink)' }}
      >
        <div className="panel w-full max-w-lg p-6">
          <div className="flex items-center gap-3">
            <Logo className="h-9 w-9" />
            <div>
              <p className="text-[13.5px] font-semibold">Mesh-Compute hit a UI error</p>
              <p className="mt-0.5 text-[11.5px]" style={{ color: 'var(--ink-3)' }}>
                The control plane keeps running in the background.
              </p>
            </div>
          </div>
          <pre
            className="mono mt-4 max-h-40 overflow-auto rounded-md border p-3 text-[11px] leading-relaxed"
            style={{
              borderColor: 'var(--bad-line)',
              background: 'var(--bad-wash)',
              color: 'var(--bad)',
            }}
          >
            {this.state.error.message}
          </pre>
          <div className="mt-4 flex gap-2">
            <button className="btn-primary" onClick={() => window.location.reload()}>
              Reload window
            </button>
            <button className="btn-secondary" onClick={() => this.setState({ error: null })}>
              Try again
            </button>
          </div>
        </div>
      </div>
    )
  }
}
