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
  // In a small window it still has room, without scrolling
  await page.setViewportSize({ width: 320, height: 480 });
  await expect(async () => {
    const box = await history.getByTestId('ink-canvas').boundingBox();
    const buttons = await history.getByRole('button', { name: 'Restore this version' }).boundingBox();
    expect(Math.min((box?.y ?? 0) + (box?.height ?? 0), buttons?.y ?? 0) - (box?.y ?? 0)).toBeGreaterThan(150);
  }).toPass({ timeout: 5000 });
  await page.setViewportSize({ width: 1280, height: 720 });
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

const TAGS = ['gardening', 'kitchen', 'measurements', 'workshop', 'paint colours', 'spring', 'to do', 'ideas'];

for (const tags of [[], TAGS]) {
  test(`an old version with ${tags.length} tags can be read in a window of any size`, async ({ page }) => {
    const app = new JotteryPage(page);
    await app.setup();
    await app.createNote('Words of an old version', tags);
    // Which keeps a version with the text
    await page.getByRole('button', { name: 'Close note' }).click();
    await app.noteListItems.first().click();
    const history = await app.openVersionHistory();
    await expect(history.getByTestId('version-markdown')).toContainText('Words of an old version');
    await expect(history.getByTestId('version-pane').getByText(/^\s*#/)).toHaveCount(tags.length);

    /** The size of the part that isn't cut off by what it scrolls in, all of which is in the window */
    const seen = (selector: string) => history.locator(selector).evaluate(element => {
      let { left, top, right, bottom } = element.getBoundingClientRect();
      for (let around = element.parentElement; around && !around.matches('[role="dialog"]'); around = around.parentElement) {
        if (getComputedStyle(around).overflow === 'visible') continue;
        const box = around.getBoundingClientRect();
        [left, top] = [Math.max(left, box.left), Math.max(top, box.top)];
        [right, bottom] = [Math.min(right, box.right), Math.min(bottom, box.bottom)];
      }
      return { width: Math.max(0, right - left), height: Math.max(0, bottom - top) };
    });

    for (const [width, height] of [[320, 320], [320, 480], [360, 499], [320, 568], [375, 667], [568, 320], [667, 375], [900, 400], [1280, 720]]) {
      await test.step(`${width} by ${height}`, async () => {
        await page.setViewportSize({ width, height });
        const area = await history.getByTestId('version-pane').boundingBox();
        if (!area) throw new Error('No version on screen');
        // With the wheel, as a script can scroll what a person can't
        const scrollTo = async (isThere: () => Promise<void>) => {
          // Just above the buttons at the bottom
          await page.mouse.move(area.x + area.width / 2, height - 120);
          await page.mouse.wheel(0, -5000);
          await expect(async () => {
            await page.mouse.wheel(0, 30);
            await isThere();
          }).toPass({ timeout: 5000, intervals: [50] });
        };
        const text = history.getByRole('button', { name: 'Text', exact: true });
        const preview = history.getByRole('button', { name: 'Preview', exact: true });

        await scrollTo(() => expect(text).toBeInViewport({ ratio: 1, timeout: 50 }));
        await text.click();
        await scrollTo(() => expect(history.locator('pre')).toBeInViewport({ ratio: 1, timeout: 50 }));
        await scrollTo(() => expect(preview).toBeInViewport({ ratio: 1, timeout: 50 }));
        await preview.click();
        await scrollTo(async () => {
          const box = await seen('[data-testid="version-content"]');
          expect(box.width).toBeGreaterThanOrEqual(150);
          // In a wide window the history is only as high as a short text needs
          expect(box.height).toBeGreaterThanOrEqual(width < 1024 ? 150 : 120);
        });
      });
    }
  });
}
