import { defineConfig } from 'vite'
import react from '@vitejs/plugin-react'
// @ts-expect-error: plain JavaScript, used by the development server only
import website from './dev/website.mjs'

// Bind to IPv4 explicitly: the Tauri WebView2 runtime resolves `localhost`
// over IPv4 first, so a Vite server listening only on ::1 would be unreachable.
export default defineConfig({
  base: './',
  plugins: [react(), website()],
  server: {
    host: '127.0.0.1',
    port: 5173,
    strictPort: true,
  },
})
