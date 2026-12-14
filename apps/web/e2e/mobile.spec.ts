import { test, expect } from './fixtures';

test.describe('mobile viewport', () => {
  test.use({ viewport: { width: 390, height: 844 } });

  test('navigates the bottom bar, opens a page and reads it at 390x844', async ({ page }) => {
    await page.goto('/?demo=1');

    // At phone width the desktop rail is display:none, so the only accessible
    // primary navigation is the bottom bar.
    const mobileNav = page.getByRole('navigation', { name: 'Primary' });
    await expect(mobileNav).toBeVisible();
    await expect(page.locator('aside nav[aria-label="Primary"]')).toBeHidden();

    await mobileNav.getByRole('button', { name: 'Pages' }).click();
    await expect(page.getByRole('heading', { name: 'Pages', level: 1 })).toBeVisible();
    await expect(page.getByRole('textbox', { name: 'Mesh site address' })).toBeVisible();
    await expect(page.getByRole('article', { name: 'Mesh page' }).getByRole('heading', { name: 'Trail notes' })).toBeVisible();

    // The page must not force horizontal scrolling of the document at phone width.
    const overflow = await page.evaluate(() => document.documentElement.scrollWidth - window.innerWidth);
    expect(overflow).toBeLessThanOrEqual(1);

    await mobileNav.getByRole('button', { name: 'Help' }).click();
    await expect(page.getByLabel('Search help topics')).toBeVisible();
    await page.getByLabel('Search help topics').fill('pages');
    await expect(page.getByRole('button', { name: /Pages and sites/ }).first()).toBeVisible();
  });
});
