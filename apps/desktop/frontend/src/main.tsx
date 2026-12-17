import { StrictMode } from 'react'
import { createRoot } from 'react-dom/client'
import { HashRouter } from 'react-router-dom'
import App from './App'
import CrashScreen from './components/CrashScreen'
import './index.css'

// HashRouter: a packaged WebView loads from a custom scheme, so path-based
// routes would 404 on reload and render a white page.
createRoot(document.getElementById('root')!).render(
  <StrictMode>
    <CrashScreen>
      <HashRouter>
        <App />
      </HashRouter>
    </CrashScreen>
  </StrictMode>,
)
