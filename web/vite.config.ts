import { defineConfig } from "vite";
import react from "@vitejs/plugin-react";

// In development the Rust server runs on :8080; the dev server proxies
// WebSockets and the API to it. In production the Rust server serves dist/.
export default defineConfig({
  plugins: [react()],
  server: {
    proxy: {
      "/ws": { target: "ws://127.0.0.1:8080", ws: true },
      "/api": "http://127.0.0.1:8080",
    },
  },
  build: { target: "es2022" },
  test: { include: ["src/**/*.test.ts"] },
});
