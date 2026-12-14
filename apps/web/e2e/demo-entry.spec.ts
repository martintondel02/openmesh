import { test, expect } from './fixtures';

test.describe('demo entry', () => {
  test('loads the seeded mesh without a bridge and without runtime errors', async ({ page, bridgeRequests }) => {
    await page.goto('/?demo=1');

    await expect(page.getByRole('heading', { name: 'Chats', level: 1 })).toBeVisible();
    await expect(page.getByText('Demo data', { exact: true })).toBeVisible();
    await expect(page.getByRole('button', { name: /Demo mesh/ })).toBeVisible();

    const conversations = page.getByRole('region', { name: 'Conversations' });
    await expect(conversations).toContainText('familien');
    await expect(conversations).toContainText('nordmarka-tur');
    await expect(conversations).toContainText('Anne');

    // The demo dataset is local-only: nothing may have probed or called the bridge.
    expect(bridgeRequests).toEqual([]);
  });

  test('opens the first-run wizard from the demo deep link', async ({ page }) => {
    await page.goto('/?demo=1&onboarding=1');

    const roleStep = page.getByRole('dialog', { name: 'What is this box?' });
    await expect(roleStep).toBeVisible();
    await expect(roleStep.getByText('Three quick questions, then we apply secure defaults.')).toBeVisible();

    const phone = roleStep.getByRole('button', { name: /Phone or laptop/ });
    await expect(phone).toHaveAttribute('aria-pressed', 'true');

    await roleStep.getByRole('button', { name: 'Continue' }).click();
    const placeStep = page.getByRole('dialog', { name: 'Where are you?' });
    await expect(placeStep).toBeVisible();
    await expect(placeStep.getByRole('combobox', { name: 'Country' })).toBeVisible();

    await placeStep.getByRole('button', { name: 'Back' }).click();
    await expect(page.getByRole('dialog', { name: 'What is this box?' })).toBeVisible();

    await page
      .getByRole('dialog', { name: 'What is this box?' })
      .getByRole('button', { name: 'Do this later' })
      .click();
    await expect(page.getByRole('dialog', { name: 'What is this box?' })).toBeHidden();
  });
});
