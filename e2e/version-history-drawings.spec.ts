import { test, expect, type Page } from '@playwright/test';
import { JotteryPage } from './page-objects';

/** Old versions of a drawing, looked at as pictures and restored */

const LINE: [number, number][] = [[0.45, 0.3], [0.55, 0.35]];
const ANOTHER_LINE: [number, number][] = [[0.45, 0.45], [0.55, 0.5]];

/** The strokes on the page of the only note, as stored */
function storedStrokes(page: Page): Promise<number | null> {
  return page.evaluate(async () => {
    const { noteRepository } = await import('/src/lib/services/noteRepository.ts' as string);
    const { noteService } = await import('/src/lib/services/noteService.ts' as string);
    const { loadDrawing } = await import('/src/lib/services/inkService.ts' as string);
    const { readDrawingNote } = await import('/src/lib/utils/drawingNote.ts' as string);
    const [{ id }] = await noteRepository.getAll();
    const note = await noteService.getNote(id);
    const [first] = readDrawingNote(note.content).pages;
    const attachment = note.attachments.find((listed: { id: string }) => listed.id === first?.attachmentId);
    return attachment ? (await loadDrawing(attachment)).drawing?.strokes.length ?? null : null;
  });
}

test('an old version of a drawing shows its picture, and can be restored', async ({ page }) => {
  const app = new JotteryPage(page);
  await app.setup();
  await app.createDrawing();
  await app.drawStroke(LINE);
  await page.getByRole('button', { name: 'Close note' }).click();
  await expect.poll(() => storedStrokes(page)).toBe(1);

  await app.noteListItems.first().click();
  await expect(app.pageButtons).toHaveCount(1);
  await app.drawStroke(ANOTHER_LINE);
  await page.getByRole('button', { name: 'Close note' }).click();
  await expect.poll(() => storedStrokes(page)).toBe(2);
  await app.noteListItems.first().click();
  await expect(app.pageButtons.locator('img')).toHaveCount(1);

  const history = await app.openVersionHistory();
  const entries = history.getByRole('button', { name: /^v\d+/ });
  const pages = history.getByTestId('version-page');
  /** The pixels of the page that is shown */
  const picture = async () => {
    await expect(pages).toHaveCount(1);
    const image = pages.locator('img');
    await expect(image).toBeVisible();
    return image.evaluate(async (img: HTMLImageElement) => {
      await img.decode();
      const canvas = document.createElement('canvas');
      canvas.width = img.naturalWidth;
      canvas.height = img.naturalHeight;
      canvas.getContext('2d')?.drawImage(img, 0, 0);
      return canvas.toDataURL();
    });
  };

  // The newest has both lines
  await entries.first().click();
  await expect(history.getByText('1 page changed, 1 removed')).toBeVisible();
  const newer = await picture();

  await entries.nth(1).click();
  await expect(history.getByText('1 page changed', { exact: true })).toBeVisible();
  expect(await picture()).not.toBe(newer);

  // With the keyboard, to the page and back
  await pages.getByRole('button').focus();
  await page.keyboard.press('Enter');
  await expect(history.getByTestId('ink-canvas')).toBeVisible();
  expect((await history.getByTestId('ink-canvas').boundingBox())?.height).toBeGreaterThan(250);
  await page.keyboard.press('Escape');
  await expect(pages.getByRole('button')).toBeFocused();

  await history.getByRole('button', { name: 'Text', exact: true }).click();
  await expect(history.getByText(/!\[.*\]\(attachment:/)).toBeVisible();
  await history.getByRole('button', { name: 'Restore this version' }).click();
  await page.getByRole('button', { name: 'Restore', exact: true }).click();
  await expect(history).toBeHidden();
  await expect.poll(() => storedStrokes(page)).toBe(1);
  await expect(app.pageButtons).toHaveCount(1);
  await expect(app.pageButtons.locator('img')).toBeVisible();
});

for (const [width, height] of [[667, 375], [568, 320], [375, 667], [900, 400]]) {
  test(`an old version can be read in a window of ${width} by ${height}`, async ({ page }) => {
    const app = new JotteryPage(page);
    await app.setup();
    await app.createNote('Words of an old version');
    // Which keeps a version with the text
    await page.getByRole('button', { name: 'Close note' }).click();
    await app.noteListItems.first().click();
    const history = await app.openVersionHistory();
    await expect(history.getByTestId('version-markdown')).toContainText('Words of an old version');
    await page.setViewportSize({ width, height });

    // With the wheel, as a script can scroll what a person can't
    const area = await history.getByTestId('version-pane').boundingBox();
    if (!area) throw new Error('No version on screen');
    await page.mouse.move(area.x + area.width / 2, area.y + area.height / 2);
    const reach = (what: ReturnType<typeof history.locator>) => expect(async () => {
      await page.mouse.wheel(0, 40);
      await expect(what).toBeInViewport({ ratio: 1, timeout: 200 });
    }).toPass({ timeout: 5000 });

    await reach(history.getByRole('button', { name: 'Text', exact: true }));
    await reach(history.getByTestId('version-markdown').getByText('Words of an old version'));
    await page.mouse.wheel(0, -2000);
    await reach(history.getByRole('button', { name: 'Text', exact: true }));
    await history.getByRole('button', { name: 'Text', exact: true }).click();
    await reach(history.locator('pre'));
  });
}
