import { defineConfig, devices } from "@playwright/test";

export default defineConfig({
  testDir: "./tests/e2e",
  timeout: 30_000,
  expect: {
    timeout: 5_000,
  },
  use: {
    // Set from the server's own output (`webServer.wait`) before the tests start.
    baseURL: `http://127.0.0.1:${process.env.VOX_E2E_PORT}`,
    trace: "on-first-retry",
  },
  // Every run starts its own server on a free port, so it never tests a server that another
  // checkout or `bun run dev` left running.
  webServer: {
    command: "bunx vite --host 127.0.0.1 --port 0",
    // On-device processing: a compute server on this machine must not take part in the tests.
    env: { VITE_STUTTER_SERVER_URL: "", FORCE_COLOR: "0" },
    wait: { stdout: /Local:\s+http:\/\/127\.0\.0\.1:(?<vox_e2e_port>\d+)/ },
    timeout: 120_000,
  },
  projects: [
    {
      name: "chromium",
      use: { ...devices["Desktop Chrome"] },
    },
    {
      name: "chromium-fake-media",
      use: {
        ...devices["Desktop Chrome"],
        launchOptions: {
          args: ["--use-fake-device-for-media-stream", "--use-fake-ui-for-media-stream"],
        },
      },
    },
  ],
});
