import { defineConfig } from "@playwright/test";

const PORT = 8799;

// Runs the real Rust server (in-memory storage) serving the built app. It
// compacts every 50 ops so the tests also cover snapshot joins.
// Locally this uses the installed Chrome; CI installs Playwright's Chromium.
export default defineConfig({
  testDir: "e2e",
  timeout: 30_000,
  fullyParallel: true,
  reporter: process.env.CI ? "github" : "list",
  use: {
    baseURL: `http://127.0.0.1:${PORT}`,
    channel: process.env.CI ? undefined : "chrome",
    viewport: { width: 1200, height: 800 },
  },
  webServer: {
    command: `../target/release/proofboard-server --memory --compact-every 50 --addr 127.0.0.1:${PORT} --static-dir dist`,
    url: `http://127.0.0.1:${PORT}/healthz`,
    reuseExistingServer: false,
  },
});
