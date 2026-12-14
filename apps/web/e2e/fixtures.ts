import { test as base, expect } from '@playwright/test';

/**
 * Shared E2E fixtures.
 *
 * The web app is started by `vite preview` in playwright.config.ts. Every test:
 *  - forces demo mode via localStorage before the app boots, so no `/api/health`
 *    probe and no bridge is needed (the URL `?demo=1` is still used for clarity);
 *  - fails if the page logs a console error or throws;
 *  - fails if the page requests anything other than the local preview origin
 *    (no bridge on :8787, no external network).
 *
 * These guarantees are asserted after the test body, so an individual test can
 * still inspect the arrays when it wants a more specific message.
 */
const DEMO_ORIGIN = 'http://127.0.0.1:4173';

export const test = base.extend<{
  consoleErrors: string[];
  bridgeRequests: string[];
  remoteRequests: string[];
}>({
  consoleErrors: [
    async ({ page }, use) => {
      const errors: string[] = [];
      page.on('console', (message) => {
        if (message.type() === 'error') errors.push(message.text());
      });
      page.on('pageerror', (error) => {
        errors.push(`pageerror: ${error.message}`);
      });
      await use(errors);
      expect(errors, 'the app must not log browser console errors').toEqual([]);
    },
    { auto: true },
  ],
  bridgeRequests: [
    async ({ page }, use) => {
      const requests: string[] = [];
      page.on('request', (request) => {
        if (/(?:127\.0\.0\.1|localhost):8787(?:[/?]|$)/.test(request.url())) requests.push(request.url());
      });
      await use(requests);
      expect(requests, 'demo mode must not call the bridge on port 8787').toEqual([]);
    },
    { auto: true },
  ],
  remoteRequests: [
    async ({ page }, use) => {
      const requests: string[] = [];
      page.on('request', (request) => {
        try {
          if (new URL(request.url()).origin !== DEMO_ORIGIN) requests.push(request.url());
        } catch {
          requests.push(request.url());
        }
      });
      await use(requests);
      expect(requests, 'the demo suite must stay on the local preview origin').toEqual([]);
    },
    { auto: true },
  ],
});

test.beforeEach(async ({ page }) => {
  await page.addInitScript(() => {
    try {
      localStorage.setItem('openmesh.demo', '1');
    } catch {
      // Storage can be unavailable in hardened webviews; ?demo=1 still forces demo mode.
    }
  });
});

export { expect };
