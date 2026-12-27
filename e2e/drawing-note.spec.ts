import { test, expect, type Page } from '@playwright/test';
import { JotteryPage } from './page-objects';

/** Making a note of the Drawing type, and what the list says of it */

const typePicker = (page: Page) => page.locator('select').filter({ has: page.locator('option[value="drawing"]') });

test.describe('Drawing notes', () => {
  test.beforeEach(async ({ page }) => {
    await new JotteryPage(page).setup();
  });

  test('New drawing makes a drawing, and uses a blank one again', async ({ page }) => {
    const app = new JotteryPage(page);

    await page.getByTestId('btn-new-drawing').click();
    await expect(typePicker(page)).toHaveValue('drawing');
    await expect(app.noteListItems).toHaveCount(1);
    await expect(app.noteListItems.first()).toContainText('No pages');

    // A blank drawing isn't a blank note, nor the other way round
    await app.newNoteButton.click();
    await expect(app.noteListItems).toHaveCount(2);
    await expect(typePicker(page)).toHaveValue('markdown');

    await page.getByTestId('btn-new-drawing').click();
    await expect(typePicker(page)).toHaveValue('drawing');
    await expect(app.noteListItems).toHaveCount(2);
  });

  test('the command palette makes a drawing', async ({ page }) => {
    await page.keyboard.press('ControlOrMeta+Shift+P');
    await page.keyboard.insertText('New Drawing');
    await page.keyboard.press('Enter');
    await expect(typePicker(page)).toHaveValue('drawing');
  });

  test('a note with text cannot become a drawing, and says so', async ({ page }) => {
    const app = new JotteryPage(page);
    await app.createNote('Words that must stay in sight');

    await typePicker(page).selectOption('drawing');
    await expect(page.getByText('Only an empty note can become a drawing')).toBeVisible();
    await expect(typePicker(page)).toHaveValue('markdown');
    await expect(app.editorContent).toContainText('Words that must stay in sight');
  });

  test('an empty note can become a drawing', async ({ page }) => {
    const app = new JotteryPage(page);
    await app.newNoteButton.click();
    await typePicker(page).selectOption('drawing');
    await expect(typePicker(page)).toHaveValue('drawing');
    await expect(app.noteListItems.first()).toContainText('No pages');
  });
});

test('New drawing opens a drawing on a small screen', async ({ page }) => {
  await page.setViewportSize({ width: 375, height: 667 });
  await new JotteryPage(page).setup();
  const button = page.getByRole('button', { name: 'New drawing', exact: true });
  await expect(button).toBeInViewport({ ratio: 1 });
  await button.click();
  await expect(typePicker(page)).toHaveValue('drawing');
});
