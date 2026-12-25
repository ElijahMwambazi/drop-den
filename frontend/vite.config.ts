import { defineConfig } from "vite";
import react from "@vitejs/plugin-react";

const apiTarget = process.env.DROP_DEN_API_TARGET ?? "http://localhost:8080";
const wsTarget = apiTarget.replace(/^http/, "ws");
// LAN-reachable by default so phones can test against a development-mode backend. `tauri dev`
// sets this to 127.0.0.1: the desktop sidecar never trusts forwarded headers, so any LAN client
// that reached this proxy would look like a loopback client and could claim the host role.
const devHost = process.env.DROP_DEN_DEV_HOST ?? "0.0.0.0";

export default defineConfig({
  plugins: [react()],
  server: {
    host: devHost,
    port: 5173,
    proxy: {
      "/api": {
        target: apiTarget,
        changeOrigin: true,
        // The backend (development mode only) needs the real client address to
        // tell the host machine from LAN devices.
        xfwd: true,
      },
      "/ws": {
        target: wsTarget,
        ws: true,
        changeOrigin: true,
        xfwd: true,
      },
    },
  },
});
