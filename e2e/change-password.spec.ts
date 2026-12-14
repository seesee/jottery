/**
 * A vault without sync can change its password (parity-10). The form used to sit
 * in the Sync tab, shown only once a server was connected.
 */

import { test, expect } from '@playwright/test';
import { JotteryPage } from './page-objects';

test.describe('Change password', () => {
  test('a local-only vault changes its password from Settings, and unlocks with the new one', async ({ page }) => {
    const jp = new JotteryPage(page);
    const oldPassword = 'test-password-123';
    const newPassword = 'a-new-password-456';
    await jp.setup(oldPassword);

    expect(await jp.openSettings()).toBe(true);
    const settings = jp.dialog.first();

    await settings.getByRole('button', { name: 'Change Password' }).click();
    await settings.locator('#change-current-password').fill(oldPassword);
    await settings.locator('#change-new-password').fill(newPassword);
    await settings.locator('#change-confirm-password').fill(newPassword);
    await settings.getByRole('button', { name: 'Change Password' }).last().click();

    await expect(page.getByText('Password changed successfully')).toBeVisible({ timeout: 15000 });

    // The new password opens the vault after a reload, and the old one doesn't
    await page.reload();
    const unlockField = page.locator('input[type="password"]');
    await expect(unlockField).toBeEnabled({ timeout: 10000 });
    const unlockButton = page.locator('button').filter({ hasText: /Unlock/i }).first();

    await unlockField.fill(oldPassword);
    await unlockButton.click();
    await expect(page.getByText(/incorrect password/i).first()).toBeVisible({ timeout: 15000 });

    await unlockField.fill(newPassword);
    await unlockButton.click();
    await expect(jp.appLoaded.first()).toBeVisible({ timeout: 15000 });
  });
});
