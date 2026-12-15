import { test, expect } from './fixtures';

test.describe('pages', () => {
  test('opens the bundled example site, navigates pages and reopens them from the cache', async ({ page }) => {
    await page.goto('/pages?demo=1');

    await expect(page.getByRole('heading', { name: 'Pages', level: 1 })).toBeVisible();
    const article = page.getByRole('article', { name: 'Mesh page' });
    await expect(article.getByRole('heading', { name: 'Trail notes' })).toBeVisible();

    // The demo fixture is presented as an example, never as "Checked".
    await expect(page.getByText('Example site', { exact: true }).first()).toBeVisible();
    await expect(page.getByText(/Bundled example · no bridge or radio/)).toBeVisible();
    await expect(page.getByText('Checked', { exact: true })).toHaveCount(0);

    // The address bar reflects the canonical short-form display only.
    await expect(page.getByRole('textbox', { name: 'Mesh site address' })).toHaveValue(/^om:\/\/[0-9a-f]{64}\/index$/);

    // Explicit same-site navigation: uncached first, so it comes from the bundled source.
    const pageNav = page.getByRole('navigation', { name: 'Pages in this site' });
    await pageNav.getByRole('button', { name: 'About this site' }).click();
    await expect(article.getByRole('heading', { name: 'About this site' })).toBeVisible();
    await expect(page.getByText(/Bundled example · no bridge or radio/)).toBeVisible();

    // Going back is cache-first: the saved copy is labelled as opening offline.
    await pageNav.getByRole('button', { name: 'Trail notes' }).click();
    await expect(article.getByRole('heading', { name: 'Trail notes' })).toBeVisible();
    await expect(page.getByText(/Saved .*opens offline/)).toBeVisible();

    // A reload must reopen the saved index from device storage, still without a bridge.
    await page.reload();
    await expect(article.getByRole('heading', { name: 'Trail notes' })).toBeVisible();
    await expect(page.getByText(/Saved .*opens offline/)).toBeVisible();
    await expect(page.getByText('Example site', { exact: true }).first()).toBeVisible();
  });

  test('rejects web URLs in the mesh address bar and shows an actionable error', async ({ page }) => {
    await page.goto('/pages?demo=1');
    await expect(page.getByRole('article', { name: 'Mesh page' })).toBeVisible();

    const address = page.getByRole('textbox', { name: 'Mesh site address' });
    await address.fill('https://example.com/trail');
    await page.getByRole('button', { name: 'Open', exact: true }).click();

    const alert = page.getByRole('alert');
    await expect(alert).toContainText('This is a mesh address bar; open web links in your browser.');
    await expect(alert.getByRole('button', { name: 'How addresses work' })).toBeVisible();

    // The browser document never navigates to the rejected URL.
    await expect.poll(() => new URL(page.url()).pathname).toBe('/pages');
    expect(page.url()).not.toContain('example.com');
  });

  test('rejects a short site key and offers a recovery path', async ({ page }) => {
    await page.goto('/pages?demo=1');
    await expect(page.getByRole('article', { name: 'Mesh page' })).toBeVisible();

    await page.getByRole('textbox', { name: 'Mesh site address' }).fill('om://not-the-full-key/about');
    await page.getByRole('button', { name: 'Open', exact: true }).click();

    const alert = page.getByRole('alert');
    await expect(alert).toContainText('The site key must be the full 64 hexadecimal characters.');

    // No dead end: the empty state offers the bundled example site again, and the
    // previous page is still in the device cache.
    await expect(page.getByText('Open a mesh site', { exact: true })).toBeVisible();
    await page.getByRole('button', { name: 'Open the example site' }).last().click();
    await expect(page.getByRole('article', { name: 'Mesh page' })).toContainText('Trail notes');
  });
});
