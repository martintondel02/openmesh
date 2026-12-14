import { test, expect } from './fixtures';

test.describe('help center', () => {
  test('opens the "Pages and sites" topic from the bundled handbook', async ({ page }) => {
    await page.goto('/?demo=1&screen=help');

    const topics = page.getByRole('complementary', { name: 'Help topics' });
    await expect(topics).toBeVisible();
    await expect(topics.getByLabel('Search help topics')).toBeVisible();

    await topics.getByRole('button', { name: /Pages and sites/ }).click();

    await expect(page).toHaveURL(/\/help\/pages/);
    const reader = page.getByRole('region', { name: 'Help topic' });
    await expect(reader.getByRole('heading', { name: 'Pages and sites' })).toBeVisible();
    await expect(reader.getByRole('heading', { name: 'What it is' })).toBeVisible();
    await expect(reader.getByText(/Mesh sites are small pages you can read over the radio/)).toBeVisible();
    await expect(reader.getByRole('heading', { name: /What .*checked.* means/ })).toBeVisible();
  });

  test('deep-links straight to the Pages topic in demo mode', async ({ page }) => {
    await page.goto('/help/pages?demo=1');

    const reader = page.getByRole('region', { name: 'Help topic' });
    await expect(reader.getByRole('heading', { name: 'Pages and sites' })).toBeVisible();
    await expect(reader.getByText(/A page you have already opened is saved/)).toBeVisible();
    await expect(page.getByRole('button', { name: 'Copy link' })).toBeVisible();
  });

  test('shows the no-results empty state for an unmatched search', async ({ page }) => {
    await page.goto('/?demo=1&screen=help');

    const topics = page.getByRole('complementary', { name: 'Help topics' });
    await expect(topics.getByLabel('Search help topics')).toBeVisible();
    await topics.getByLabel('Search help topics').fill('zzzz-no-such-topic-zzzz');

    await expect(page.getByText('No matching topics', { exact: true })).toBeVisible();
    await expect(page.getByText('Try fewer words, or switch the audience filter.')).toBeVisible();
  });
});
