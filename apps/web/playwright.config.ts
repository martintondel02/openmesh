import { defineConfig, devices } from '@playwright/test';

/**
 * Playwright end-to-end suite for the web/PWA client.
 *
 * Runs against `vite preview` (the production bundle) on a fixed loopback port so
 * the demo-mode tests never depend on a bridge, a radio or non-localhost network.
 * Build first (`pnpm build`) or run `pnpm test:e2e`, whose pretest hook builds.
 * Chromium only keeps CI fast; traces and screenshots are kept on failure.
 */
const HOST = '127.0.0.1';
const PORT = 4173;
const baseURL = `http://${HOST}:${PORT}`;

export default defineConfig({
  testDir: './e2e',
  outputDir: './test-results',
  fullyParallel: true,
  forbidOnly: Boolean(process.env.CI),
  retries: process.env.CI ? 1 : 0,
  workers: process.env.CI ? 2 : undefined,
  timeout: 30_000,
  expect: { timeout: 7_000 },
  reporter: process.env.CI
    ? [['github'], ['list'], ['html', { outputFolder: 'playwright-report', open: 'never' }]]
    : [['list'], ['html', { outputFolder: 'playwright-report', open: 'never' }]],
  use: {
    baseURL,
    trace: 'retain-on-failure',
    screenshot: 'only-on-failure',
    video: 'off',
    locale: 'en-US',
    timezoneId: 'UTC',
    navigationTimeout: 15_000,
    actionTimeout: 10_000,
  },
  projects: [
    {
      name: 'chromium',
      use: {
        ...devices['Desktop Chrome'],
        viewport: { width: 1280, height: 800 },
        reducedMotion: 'reduce',
      },
    },
  ],
  webServer: {
    // `pretest:e2e` (pnpm build) produces dist/; run `pnpm build` yourself when
    // invoking `playwright test` directly. Never reuse an unrelated server.
    command: `pnpm exec vite preview --host ${HOST} --port ${PORT} --strictPort`,
    url: `${baseURL}/`,
    reuseExistingServer: false,
    timeout: 120_000,
  },
});
