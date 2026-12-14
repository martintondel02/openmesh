import { test, expect } from './fixtures';

test.describe('chats', () => {
  test('sends a message in a demo channel and shows the delivery affordance', async ({ page }) => {
    await page.goto('/?demo=1');

    const conversations = page.getByRole('region', { name: 'Conversations' });
    await conversations.getByRole('button', { name: /familien/ }).click();

    const log = page.getByRole('log', { name: 'Conversation with familien' });
    await expect(log).toBeVisible();

    const text = 'E2E demo channel message';
    await page.getByLabel('Message text').fill(text);
    await page.getByRole('button', { name: 'Send message' }).click();

    const bubble = log.locator('li').filter({ hasText: text }).last();
    await expect(bubble).toBeVisible();
    await expect(bubble.getByText(text, { exact: true })).toBeVisible();

    // Channel sends are broadcast: the UI must say so instead of showing receipts.
    const status = bubble.getByText('Sent to channel', { exact: true });
    await expect(status).toBeVisible();
    await expect(bubble.getByLabel(/Sent to channel\./)).toBeVisible();

    // The composer clears after a successful optimistic send.
    await expect(page.getByLabel('Message text')).toHaveValue('');
  });

  test('a direct message progresses to a read receipt from the demo peer', async ({ page }) => {
    await page.goto('/?demo=1');

    const conversations = page.getByRole('region', { name: 'Conversations' });
    await conversations.getByRole('button', { name: /Anne/ }).click();

    const log = page.getByRole('log', { name: 'Conversation with Anne' });
    const text = 'E2E direct delivery check';
    await page.getByLabel('Message text').fill(text);
    await page.getByRole('button', { name: 'Send message' }).click();

    const bubble = log.locator('li').filter({ hasText: text }).last();
    await expect(bubble).toBeVisible();
    await expect(bubble.getByText(text, { exact: true })).toBeVisible();

    // The mock transport acks after ~1.4 s (delivered) and ~3.6 s (read).
    await expect(bubble.getByText('Read by Anne', { exact: true })).toBeVisible({ timeout: 10_000 });
    await expect(bubble.getByLabel(/^Read by Anne\./)).toBeVisible();
  });
});
