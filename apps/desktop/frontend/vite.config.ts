import { defineConfig } from 'vite'
import react from '@vitejs/plugin-react'

// Bind to IPv4 explicitly: the Tauri WebView2 runtime resolves `localhost`
// over IPv4 first, so a Vite server listening only on ::1 would be unreachable.
export default defineConfig({
  base: './',
  plugins: [react()],
  server: {
    host: '127.0.0.1',
    port: 5173,
    strictPort: true,
  },
})
