import { defineConfig } from "@playwright/test";

// The page against the lab server, holding the fixture's two hosts. Setup wipes the lab server's records.
export default defineConfig({
  testDir: "tests",
  globalSetup: "./tests/setup.ts",
  globalTeardown: "./tests/teardown.ts",
  timeout: 30_000,
  workers: 1,
  use: { baseURL: "http://127.0.0.1:7480", viewport: { width: 1440, height: 900 } },
  projects: [{ name: "chromium", use: { browserName: "chromium" } }],
});
