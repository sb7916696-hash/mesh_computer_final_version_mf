import { StrictMode } from 'react'
import { createRoot } from 'react-dom/client'
import { HashRouter } from 'react-router-dom'
import App from './App'
import CrashScreen from './components/CrashScreen'
import { BrowserStreamPlayer } from './components/StreamView'
import { api } from './services/api'
import './index.css'

// The full-screen player window shows the stream and nothing else.
const playing = window.location.hash.startsWith('#player/')
  ? decodeURIComponent(window.location.hash.slice('#player/'.length))
  : null

// HashRouter: a packaged WebView loads from a custom scheme, so path-based
// routes would 404 on reload and render a white page.
createRoot(document.getElementById('root')!).render(
  <StrictMode>
    <CrashScreen>
      {playing !== null ? (
        <BrowserStreamPlayer
          gameName={playing}
          onClose={() => {
            void api
              .streamInput([{ type: 'release_all' }])
              .catch(() => {})
              .finally(() => api.closePlayer())
          }}
        />
      ) : (
        <HashRouter>
          <App />
        </HashRouter>
      )}
    </CrashScreen>
  </StrictMode>,
)
