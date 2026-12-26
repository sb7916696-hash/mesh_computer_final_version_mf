import { defineConfig } from "vite";
import react from "@vitejs/plugin-react";
import tailwindcss from "@tailwindcss/vite";
import { fileURLToPath } from "node:url";
import path from "node:path";

const root = path.dirname(fileURLToPath(import.meta.url));

// Dev server proxies API/SSE calls to the harness server so the UI only ever
// talks to its own origin (production: the server serves `dist` directly).
const apiTarget = process.env.HARNESS_API_TARGET ?? "http://127.0.0.1:4747";
const port = Number(process.env.HARNESS_WEB_PORT ?? 4748);

export default defineConfig({
  root,
  plugins: [react(), tailwindcss()],
  server: {
    host: "127.0.0.1",
    port,
    strictPort: true,
    proxy: {
      "/api": {
        target: apiTarget,
        changeOrigin: false,
        // SSE must not be buffered by the proxy.
        configure: (proxy) => {
          proxy.on("proxyReq", (request) => {
            if (request.path?.includes("/events")) {
              request.setHeader("accept-encoding", "identity");
            }
          });
        },
      },
    },
  },
  build: {
    outDir: "dist",
    emptyOutDir: true,
    sourcemap: false,
  },
});
