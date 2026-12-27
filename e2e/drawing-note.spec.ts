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

test('a blank note that was filled elsewhere is not opened as a new one, nor wiped', async ({ page }) => {
  const app = new JotteryPage(page);
  await app.setup();
  await app.newNoteButton.click();
  await expect(app.noteListItems).toHaveCount(1);

  // As another tab would, of which this one hears nothing
  const id = await page.evaluate(async () => {
    const { noteRepository } = await import('/src/lib/services/noteRepository.ts' as string);
    const { noteService } = await import('/src/lib/services/noteService.ts' as string);
    const [note] = await noteRepository.getAll();
    await noteService.updateNote(note.id, { content: 'From another tab' });
    return note.id;
  });
  await app.newNoteButton.click();
  await expect(app.noteListItems).toHaveCount(2);
  expect(await page.evaluate(async id => {
    const { noteService } = await import('/src/lib/services/noteService.ts' as string);
    return (await noteService.getNote(id)).content;
  }, id)).toBe('From another tab');
});

for (const width of [320, 375]) {
  test(`New drawing can be reached from the list and the editor at ${width} px`, async ({ page }) => {
    await page.setViewportSize({ width, height: 667 });
    const app = new JotteryPage(page);
    await app.setup();
    const inHeader = page.getByTestId('btn-new-drawing-mobile');
    const inMenu = page.getByTestId('btn-new-drawing-menu');

    await expect(app.newNoteButtonMobile).toBeInViewport({ ratio: 1 });
    if (width === 375) await expect(inHeader).toBeInViewport({ ratio: 1 });
    await app.hamburgerMenu.click();
    await expect(inMenu).toBeInViewport({ ratio: 1 });
    await inMenu.click();
    await expect(typePicker(page)).toHaveValue('drawing');

    // Now in the editor
    await expect(app.newNoteButtonMobile).toBeInViewport({ ratio: 1 });
    await app.newNoteButtonMobile.click();
    await expect(typePicker(page)).toHaveValue('markdown');
    await app.hamburgerMenu.click();
    await inMenu.click();
    await expect(typePicker(page)).toHaveValue('drawing');
  });
}

test('New drawing opens a drawing on a small screen', async ({ page }) => {
  await page.setViewportSize({ width: 375, height: 667 });
  await new JotteryPage(page).setup();
  const button = page.getByRole('button', { name: 'New drawing', exact: true });
  await expect(button).toBeInViewport({ ratio: 1 });
  await button.click();
  await expect(typePicker(page)).toHaveValue('drawing');
});
