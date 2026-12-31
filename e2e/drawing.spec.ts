import { test, expect, type Page } from '@playwright/test';
import { JotteryPage } from './page-objects';

/**
 * Drawing inside a note. What is stored is read through the app's own modules, and no
 * pixels are compared: how strokes look is tested in ink/.
 */

const PASSWORD = 'test-password-123';
const LINE: [number, number][] = [[0.45, 0.3], [0.55, 0.35]];
const ANOTHER_LINE: [number, number][] = [[0.45, 0.45], [0.55, 0.5]];

interface StoredNote {
  id: string;
  text: string;
  /** The attachments the text shows, in order */
  references: string[];
  /** Those the note lists, with the number of strokes of each drawing */
  drawings: { id: string; filename: string; kind: string; strokes: number }[];
  deleted: boolean;
}

/** The stored note whose text has this in it */
async function storedNote(page: Page, containing: string): Promise<StoredNote> {
  const found = await page.evaluate(async containing => {
    const { noteRepository } = await import('/src/lib/services/noteRepository.ts' as string);
    const { noteService } = await import('/src/lib/services/noteService.ts' as string);
    const { attachmentService } = await import('/src/lib/services/attachmentService.ts' as string);
    const { loadDrawing } = await import('/src/lib/services/inkService.ts' as string);

    for (const { id } of await noteRepository.getAll()) {
      const note = await noteService.getNote(id);
      if (!note?.content.includes(containing)) continue;
      const drawings = [];
      for (const attachment of note.attachments) {
        const loaded = await loadDrawing(attachment);
        drawings.push({
          id: attachment.id,
          filename: await attachmentService.getDecryptedFilename(attachment),
          kind: loaded.kind,
          strokes: loaded.drawing?.strokes.length ?? 0,
        });
      }
      const references = [...note.content.matchAll(/attachment:([0-9a-f-]+)/g)].map(match => match[1]);
      return { id, text: note.content, references, drawings, deleted: note.deleted };
    }
    return null;
  }, containing);
  if (!found) throw new Error(`No stored note contains "${containing}"`);
  return found;
}

/** The stored note, once the blank lines that `openMarkdownNote` typed are in it */
async function savedNote(page: Page): Promise<StoredNote> {
  await expect(async () => expect((await storedNote(page, 'Sketches')).text).toMatch(/\n\n$/)).toPass();
  return storedNote(page, 'Sketches');
}

/** Add files to the open note, with a reference to each, as if they had come with a sync */
async function addToNote(page: Page, noteId: string, files: { name: string; make: 'picture' | 'malformed' | 'newer' | 'missing' }[]) {
  await page.evaluate(async ({ noteId, files }) => {
    const { crc32 } = await import('/ink/src/png.ts' as string);
    const { attachmentService } = await import('/src/lib/services/attachmentService.ts' as string);
    const { attachmentRepository } = await import('/src/lib/services/attachmentRepository.ts' as string);
    const { noteService } = await import('/src/lib/services/noteService.ts' as string);
    const { attachmentMarkdown } = await import('/src/lib/utils/attachmentMarkdown.ts' as string);
    const { inkCodec } = await import('/src/lib/utils/inkCodec.ts' as string);
    const { updateNoteInStoreAndSearch } = await import('/src/lib/stores/storeHelpers.ts' as string);
    const { remoteNoteUpdate } = await import('/src/lib/stores/appStore.ts' as string);

    const canvas = document.createElement('canvas');
    canvas.width = canvas.height = 40;
    canvas.getContext('2d')?.fillRect(5, 5, 20, 20);
    const picture = await new Promise<Blob>(resolve => canvas.toBlob(blob => resolve(blob as Blob)));
    const png = new Uint8Array(await picture.arrayBuffer());

    const withInk = (data: Uint8Array) => {
      const chunk = new Uint8Array(12 + data.length);
      const view = new DataView(chunk.buffer);
      view.setUint32(0, data.length);
      chunk.set([...'joIK'].map(letter => letter.charCodeAt(0)), 4);
      chunk.set(data, 8);
      view.setUint32(8 + data.length, crc32(chunk.subarray(4, 8 + data.length)));
      const afterHeader = 8 + 25;
      return new Uint8Array([...png.slice(0, afterHeader), ...chunk, ...png.slice(afterHeader)]);
    };
    const later = inkCodec.deflate(new TextEncoder().encode('{"v":2}'));
    const bytes = {
      picture: png,
      missing: png,
      malformed: withInk(Uint8Array.of(1, 9, 9)),
      newer: withInk(Uint8Array.of(2, ...later)),
    };

    const note = await noteService.getNote(noteId);
    let { content } = note;
    const attachments = [...note.attachments];
    for (const { name, make } of files) {
      const attachment = await attachmentService.addAttachment(new File([bytes[make]], name, { type: 'image/png' }));
      attachments.push(attachment);
      content += `\n\n${attachmentMarkdown(attachment, name, '')}`;
      if (make === 'missing') await attachmentRepository.deleteAll(attachment.id);
    }
    await noteService.updateNote(noteId, { content, attachments });
    updateNoteInStoreAndSearch(await noteService.getNote(noteId));
    remoteNoteUpdate.set({ ids: [noteId] });
  }, { noteId, files });
}

async function openMarkdownNote(page: Page, app: JotteryPage, text: string) {
  await app.createNote(text);
  await page.locator('select').filter({ has: page.locator('option[value="markdown"]') }).selectOption('markdown');
  // The drawing goes in a paragraph of its own
  await app.editorContent.click();
  await page.keyboard.press('ControlOrMeta+End');
  await page.keyboard.insertText('\n\n');
}

async function unlock(page: Page, app: JotteryPage) {
  const password = page.locator('#password');
  await expect(password).toBeVisible({ timeout: 30000 });
  await password.fill(PASSWORD);
  await password.press('Enter');
  await expect(app.appLoaded.first()).toBeVisible({ timeout: 30000 });
}

const preview = (page: Page) => page.locator('[data-preview-container]');
const editButtons = (page: Page) => page.getByRole('button', { name: 'Edit drawing', exact: true });
/** Named as in American English, which the browser asks for */
const customField = (page: Page) => page.getByRole('textbox', { name: 'Custom color' });
const colourSquare = (page: Page) => page.getByRole('slider', { name: 'Saturation and brightness' });
const discardQuestion = (page: Page) => page.getByRole('dialog').filter({ hasText: 'Discard changes to this drawing?' });

async function expectImageToShow(page: Page, index = 0) {
  const image = preview(page).locator('img').nth(index);
  await expect(image).toBeVisible();
  await expect.poll(() => image.evaluate((img: HTMLImageElement) => img.naturalWidth)).toBeGreaterThan(0);
}

test.describe('Drawing in a note', () => {
  let app: JotteryPage;

  test.beforeEach(async ({ page }) => {
    app = new JotteryPage(page);
    await app.setup();
    await openMarkdownNote(page, app, 'Sketches of the shed');
  });

  /** A note with one drawing of one stroke, shown in the preview */
  async function withOneDrawing(page: Page): Promise<StoredNote> {
    await app.insertDrawing();
    await app.drawStroke(LINE);
    await app.finishDrawing();
    await app.previewButton.click();
    await expect(editButtons(page)).toHaveCount(1);
    return storedNote(page, 'Sketches');
  }

  test('insert, draw, and edit again', async ({ page }) => {
    await app.insertDrawing();
    await app.drawStroke(LINE);
    await app.drawStroke(ANOTHER_LINE);
    await app.finishDrawing();

    const first = await storedNote(page, 'Sketches');
    expect(first.references).toHaveLength(1);
    expect(first.drawings).toEqual([
      { id: first.references[0], filename: expect.stringMatching(/\.ink\.png$/), kind: 'drawing', strokes: 2 },
    ]);
    // The raw editor shows the reference to the one that was saved
    await expect(app.editorContent).toContainText(`attachment:${first.references[0]}`);

    await app.previewButton.click();
    await expectImageToShow(page);

    await editButtons(page).click();
    await expect(app.drawingModal).toBeVisible();
    await expect(app.drawingButton('Undo')).toBeDisabled();
    await app.drawStroke([[0.4, 0.6], [0.6, 0.6]]);
    await app.finishDrawing();

    const second = await storedNote(page, 'Sketches');
    expect(second.references).toHaveLength(1);
    expect(second.references[0]).not.toBe(first.references[0]);
    expect(second.drawings).toMatchObject([{ id: second.references[0], strokes: 3 }]);
    await expectImageToShow(page);

    const versions = await page.evaluate(async id => {
      const { versionRepository } = await import('/src/lib/services/versionRepository.ts' as string);
      return (await versionRepository.getVersionsForNote(id)).map((version: { attachments?: { id: string }[] }) =>
        (version.attachments ?? []).map(attachment => attachment.id));
    }, second.id);
    expect(versions).toContainEqual([first.references[0]]);

    const history = await app.openVersionHistory();
    await expect(history.getByRole('button', { name: /Restore/i }).first()).toBeVisible();
  });

  test('closing without a change writes nothing', async ({ page }) => {
    const before = await withOneDrawing(page);
    for (const button of ['Done', 'Cancel']) {
      await editButtons(page).click();
      await expect(app.drawingModal).toBeVisible();
      await app.drawingButton(button).click();
      await expect(app.drawingModal).toBeHidden();
    }
    expect(await storedNote(page, 'Sketches')).toEqual(before);
  });

  test('a canvas with nothing on it leaves the note as it was', async ({ page }) => {
    const before = await storedNote(page, 'Sketches');
    for (const button of ['Done', 'Cancel']) {
      await app.insertDrawing();
      await app.drawingButton(button).click();
      await expect(app.drawingModal).toBeHidden();
    }
    // Drawn and undone, too
    await app.insertDrawing();
    await app.drawStroke(LINE);
    await app.drawingButton('Undo').click();
    await app.finishDrawing();

    expect(await storedNote(page, 'Sketches')).toEqual(before);
    expect(await page.evaluate(async () => {
      const { attachmentRepository } = await import('/src/lib/services/attachmentRepository.ts' as string);
      return attachmentRepository.listAllIds();
    })).toEqual([]);
  });

  test('a new drawing goes where the cursor was, and can be undone past without harm', async ({ page }) => {
    await page.keyboard.insertText('Below');
    await page.keyboard.press('Home');
    await app.insertDrawing();
    await app.drawStroke(LINE);
    await app.finishDrawing();
    const { text, references: [id] } = await storedNote(page, 'Sketches');
    expect(text).toMatch(new RegExp(`\\n!\\[[^\\]]+\\]\\(attachment:${id}\\)Below$`));

    // The focus is back in the editor
    await page.keyboard.press('ControlOrMeta+z');
    await page.keyboard.type('typed');
    await expect(async () => expect((await storedNote(page, 'typed')).references).toEqual([id])).toPass();
  });

  test('the focus goes to the button of the drawing, also after it was replaced', async ({ page }) => {
    await withOneDrawing(page);
    await editButtons(page).click();
    await app.drawingButton('Cancel').click();
    await expect(editButtons(page)).toBeFocused();

    await editButtons(page).click();
    await app.drawStroke(ANOTHER_LINE);
    await app.finishDrawing();
    await expect(editButtons(page)).toBeFocused();
  });

  test('cancelling asks before it discards anything', async ({ page }) => {
    const before = await withOneDrawing(page);
    await editButtons(page).click();
    await app.drawStroke(ANOTHER_LINE);

    await app.drawingButton('Cancel').click();
    await discardQuestion(page).getByRole('button', { name: 'Keep drawing' }).click();
    await expect(discardQuestion(page)).toBeHidden();
    await expect(app.drawingButton('Undo')).toBeEnabled();

    // Escape is Cancel, wherever the focus is
    await app.drawingModal.focus();
    await page.keyboard.press('Escape');
    await expect(discardQuestion(page)).toBeVisible();
    await discardQuestion(page).getByRole('button', { name: 'Discard', exact: true }).click();
    await expect(app.drawingModal).toBeHidden();
    expect(await storedNote(page, 'Sketches')).toEqual(before);
  });

  test('keys pressed over the canvas do not reach the notes beneath', async ({ page }) => {
    await app.createNote('Another note entirely');
    await app.noteListItem(/Sketches/).click();
    await expect(app.editorContent).toContainText('Sketches');
    await app.insertDrawing();
    const before = await storedNote(page, 'Sketches');
    const notes = await app.noteListItems.count();

    await app.drawingModal.focus();
    for (const key of ['Delete', 'j', 'k', 'ArrowDown', 'Alt+n', 'ControlOrMeta+d']) {
      await page.keyboard.press(key);
    }
    // Nor with the focus lost to the page
    await page.evaluate(() => (document.activeElement as HTMLElement | null)?.blur());
    for (const key of ['Delete', 'j']) {
      await page.keyboard.press(key);
    }

    await expect(app.drawingModal).toBeVisible();
    await expect(page.getByRole('dialog')).toHaveCount(1);
    await app.drawStroke(LINE);
    await app.finishDrawing();

    expect(await app.noteListItems.count()).toBe(notes);
    await expect(app.editorContent).toContainText('Sketches');
    const after = await storedNote(page, 'Sketches');
    expect(after.id).toBe(before.id);
    expect(after.deleted).toBe(false);
    expect(after.drawings).toMatchObject([{ strokes: 1 }]);
  });

  test('a drawing replaced elsewhere is kept beside the other', async ({ page }) => {
    const before = await withOneDrawing(page);
    await editButtons(page).click();
    await app.drawStroke(ANOTHER_LINE);
    const theirs = await page.evaluate(async id => {
      const { noteService } = await import('/src/lib/services/noteService.ts' as string);
      const { loadDrawing, saveDrawing } = await import('/src/lib/services/inkService.ts' as string);
      const { attachments: [attachment] } = await noteService.getNote(id);
      const { drawing } = await loadDrawing(attachment);
      return (await saveDrawing(id, attachment, { ...drawing, strokes: [] })).attachment.id;
    }, before.id);
    await app.finishDrawing();

    await expect(page.getByText('This drawing was changed elsewhere')).toBeVisible();
    const after = await storedNote(page, 'Sketches');
    expect(after.references).toHaveLength(2);
    expect(after.references[0]).toBe(theirs);
    expect(after.drawings).toMatchObject([{ id: theirs, strokes: 0 }, { id: after.references[1], strokes: 2 }]);
    await expect(editButtons(page)).toHaveCount(2);
    await expect(editButtons(page).nth(1)).toBeFocused();
  });

  test('the browser asks before a page with unsaved strokes is left', async ({ page }) => {
    const before = await withOneDrawing(page);
    await editButtons(page).click();
    await expect(app.drawingModal).toBeVisible();

    const asked: string[] = [];
    let stay = true;
    page.on('dialog', dialog => {
      asked.push(dialog.type());
      return stay ? dialog.dismiss() : dialog.accept();
    });
    const reload = () => page.evaluate(() => { setTimeout(() => location.reload()); });

    // In the middle of a stroke
    await app.drawStroke(ANOTHER_LINE, { release: false });
    await reload();
    await expect.poll(() => asked).toEqual(['beforeunload']);
    await page.mouse.up();
    await expect(app.drawingModal).toBeVisible();
    await expect(app.drawingButton('Undo')).toBeEnabled();
    expect(await storedNote(page, 'Sketches')).toEqual(before);

    // Leaving all the same may lose them, but nothing else
    stay = false;
    await reload();
    await unlock(page, app);
    expect(asked).toHaveLength(2);
    expect((await storedNote(page, 'Sketches')).references).toHaveLength(1);

    // With nothing to lose it doesn't ask
    await page.reload();
    await unlock(page, app);
    expect(asked).toHaveLength(2);
  });

  test.describe('Cancel after the page was hidden, which saves', () => {
    const hide = (page: Page) => page.evaluate(() => {
      Object.defineProperty(document, 'visibilityState', { value: 'hidden', configurable: true });
      document.dispatchEvent(new Event('visibilitychange'));
      Object.defineProperty(document, 'visibilityState', { value: 'visible', configurable: true });
    });
    const strokes = async (page: Page) => (await storedNote(page, 'Sketches')).drawings.map(drawing => drawing.strokes);
    const answer = (page: Page, title: string, button: string) =>
      page.getByRole('dialog').filter({ hasText: title }).last().getByRole('button', { name: button, exact: true }).click();

    test('asks whether to remove a new drawing', async ({ page }) => {
      const before = await savedNote(page);
      await app.insertDrawing();
      await app.drawStroke(LINE);
      await hide(page);
      await expect.poll(() => strokes(page)).toEqual([1]);
      await app.drawingButton('Cancel').click();
      await answer(page, 'Remove this drawing?', 'Remove');
      await expect(app.drawingModal).toBeHidden();
      expect(await storedNote(page, 'Sketches')).toEqual(before);

      await app.insertDrawing();
      await app.drawStroke(LINE);
      await hide(page);
      await expect.poll(() => strokes(page)).toEqual([1]);
      // What came after that is kept with the rest
      await app.drawStroke(ANOTHER_LINE);
      await app.drawingButton('Cancel').click();
      await answer(page, 'Remove this drawing?', 'Keep it');
      await expect(app.drawingModal).toBeHidden();
      expect(await strokes(page)).toEqual([2]);
    });

    test('asks whether to go back to the drawing as it was', async ({ page }) => {
      await withOneDrawing(page);
      await editButtons(page).click();
      await app.drawStroke(ANOTHER_LINE);
      await hide(page);
      await expect.poll(() => strokes(page)).toEqual([2]);
      await app.drawingButton('Cancel').click();
      await answer(page, 'Go back to the drawing as it was?', 'Keep it');
      await expect(app.drawingModal).toBeHidden();
      expect(await strokes(page)).toEqual([2]);

      await editButtons(page).click();
      await app.drawStroke(LINE);
      await hide(page);
      await expect.poll(() => strokes(page)).toEqual([3]);
      await app.drawingButton('Cancel').click();
      await answer(page, 'Go back to the drawing as it was?', 'Go back');
      await expect(app.drawingModal).toBeHidden();
      expect(await strokes(page)).toEqual([2]);
      await expect(editButtons(page)).toBeFocused();
    });

    test('says so if the note could not be put back, and keeps the canvas', async ({ page }) => {
      const { id } = await withOneDrawing(page);
      await editButtons(page).click();
      await app.drawStroke(ANOTHER_LINE);
      await hide(page);
      await expect.poll(() => strokes(page)).toEqual([2]);
      await page.evaluate(async noteId => {
        const { noteService } = await import('/src/lib/services/noteService.ts' as string);
        await noteService.lockNote(noteId);
      }, id);
      await app.drawingButton('Cancel').click();
      await answer(page, 'Go back to the drawing as it was?', 'Go back');
      await expect(app.drawingModal.getByRole('alert')).toContainText("couldn't be put back");
      expect(await strokes(page)).toEqual([2]);
      await app.drawingButton('Cancel').click();
      await answer(page, 'Go back to the drawing as it was?', 'Keep it');
      await expect(app.drawingModal).toBeHidden();
    });
  });

  test('a drawing too detailed to edit is shown, and its canvas never opened', async ({ page }) => {
    const { id } = await savedNote(page);
    const cost = await page.evaluate(async noteId => {
      const { writeInk, newDrawing, renderCost } = await import('/ink/src/index.ts' as string);
      const { inkCodec } = await import('/src/lib/utils/inkCodec.ts' as string);
      const { attachmentService } = await import('/src/lib/services/attachmentService.ts' as string);
      const { noteService } = await import('/src/lib/services/noteService.ts' as string);
      const { attachmentMarkdown } = await import('/src/lib/utils/attachmentMarkdown.ts' as string);
      const { updateNoteInStoreAndSearch } = await import('/src/lib/stores/storeHelpers.ts' as string);
      const { remoteNoteUpdate } = await import('/src/lib/stores/appStore.ts' as string);
      const canvas = document.createElement('canvas');
      canvas.width = canvas.height = 40;
      const picture = await new Promise<Blob>(resolve => canvas.toBlob(blob => resolve(blob as Blob)));
      const pts = Array.from({ length: 20_000 }, (_, i) => (i === 0 ? [0, 0, 128, 0] : i % 2 ? [9990, 14100, 128, 0] : [-9990, -14100, 128, 0])).flat();
      const drawing = {
        ...newDrawing('plain', null),
        strokes: [{ id: crypto.randomUUID(), tool: 'pen', colour: '#000000', width: 20, opacity: 100, pts }],
      };
      const png = writeInk(new Uint8Array(await picture.arrayBuffer()), drawing, inkCodec);
      const attachment = await attachmentService.addAttachment(new File([png], 'big.ink.png', { type: 'image/png' }));
      const note = await noteService.getNote(noteId);
      await noteService.updateNote(noteId, {
        content: `${note.content}${attachmentMarkdown(attachment, 'big.ink.png', '')}`,
        attachments: [attachment],
      });
      updateNoteInStoreAndSearch(await noteService.getNote(noteId));
      remoteNoteUpdate.set({ ids: [noteId] });
      return renderCost(drawing);
    }, id);
    expect(cost).toBeGreaterThan(3_000_000);

    await app.previewButton.click();
    await expect(preview(page).getByText('This drawing is too detailed to edit here')).toBeVisible();
    await expect(preview(page).locator('img')).toBeVisible();
    await expect(editButtons(page)).toHaveCount(0);
    await expect(app.drawingModal).toHaveCount(0);
  });

  test('the canvas and the edit buttons say what they are', async ({ page }) => {
    await withOneDrawing(page);
    await expect(editButtons(page)).toHaveAccessibleDescription(/Drawing \d{4}-\d\d-\d\d/);
    await editButtons(page).click();
    await expect(page.getByRole('img', { name: 'Drawing canvas' })).toBeVisible();
  });

  for (const mode of ['preview', 'Visual editor']) {
    test(`a drawing that arrives while its note is open appears in the ${mode}`, async ({ page }) => {
      const { id } = await withOneDrawing(page);
      const takeBlob = () => page.evaluate(async noteId => {
        const { noteService } = await import('/src/lib/services/noteService.ts' as string);
        const { attachmentRepository } = await import('/src/lib/services/attachmentRepository.ts' as string);
        const { attachments: [{ data }] } = await noteService.getNote(noteId);
        const blob = await attachmentRepository.getBlob(data);
        await attachmentRepository.deleteBlob(data);
        // As a sync does when it has stored one, which changes no note
        (window as unknown as { arrive: () => Promise<void> }).arrive = async () => {
          const { arrivedAttachments } = await import('/src/lib/stores/appStore.ts' as string);
          await attachmentRepository.storeBlob(data, blob);
          arrivedAttachments.set(new Set([data]));
        };
      }, id);
      // Shown anew, so without what was loaded before
      await app.previewButton.click();
      await takeBlob();
      if (mode === 'preview') await app.previewButton.click();
      else await page.locator('button[title="Visual"]').click();
      const placeholder = page.getByText("hasn't synced to this device yet");
      await expect(placeholder).toBeVisible();

      await page.evaluate(() => (window as unknown as { arrive: () => Promise<void> }).arrive());

      await expect(editButtons(page)).toBeVisible();
      await expect(placeholder).toBeHidden();
    });
  }

  test.describe('strokes that are not saved yet', () => {
    test('are saved by a lock, with the one being drawn', async ({ page }) => {
      const before = await withOneDrawing(page);
      await editButtons(page).click();
      await app.drawStroke(ANOTHER_LINE);
      await app.drawStroke([[0.4, 0.6], [0.6, 0.6]], { release: false });
      await page.keyboard.press('Alt+l');

      await unlock(page, app);
      await page.mouse.up();
      const after = await storedNote(page, 'Sketches');
      expect(after.references).toHaveLength(1);
      expect(after.references[0]).not.toBe(before.references[0]);
      expect(after.drawings).toMatchObject([{ id: after.references[0], strokes: 3 }]);

      await app.noteListItem(/Sketches/).click();
      await editButtons(page).click();
      await expect(app.drawingModal).toBeVisible();
      await expect(app.drawingButton('Undo')).toBeDisabled();
    });

    test('are reported after the unlock if the lock could not save them', async ({ page }) => {
      const before = await withOneDrawing(page);
      await editButtons(page).click();
      await app.drawStroke(ANOTHER_LINE);
      await page.evaluate(async () => {
        const { attachmentService } = await import('/src/lib/services/attachmentService.ts' as string);
        attachmentService.prepareAttachment = async () => { throw new Error('No space'); };
      });
      await page.keyboard.press('Alt+l');

      await unlock(page, app);
      await expect(page.getByRole('alert').filter({ hasText: /drawing/i })).toBeVisible();
      expect(await storedNote(page, 'Sketches')).toEqual(before);
    });

    test('are saved when the page is hidden, and the canvas stays', async ({ page }) => {
      const before = await withOneDrawing(page);
      await editButtons(page).click();
      await app.drawStroke(ANOTHER_LINE);
      await page.evaluate(() => {
        Object.defineProperty(document, 'visibilityState', { value: 'hidden', configurable: true });
        document.dispatchEvent(new Event('visibilitychange'));
      });
      await expect.poll(async () => (await storedNote(page, 'Sketches')).drawings.map(({ strokes }) => strokes)).toEqual([2]);
      const hidden = await storedNote(page, 'Sketches');
      expect(hidden.references[0]).not.toBe(before.references[0]);

      // Going on replaces the one just saved
      await expect(app.drawingModal).toBeVisible();
      await app.drawStroke([[0.4, 0.6], [0.6, 0.6]]);
      await app.finishDrawing();
      expect((await storedNote(page, 'Sketches')).drawings).toMatchObject([{ strokes: 3 }]);
    });

    test('are saved to their own note when another is opened', async ({ page }) => {
      await app.createNote('Another note entirely');
      await app.noteListItem(/Sketches/).click();
      await expect(app.editorContent).toContainText('Sketches');
      await withOneDrawing(page);
      const other = await storedNote(page, 'Another note');
      await editButtons(page).click();
      await app.drawStroke(ANOTHER_LINE);
      // As a link or a sync might, as the canvas covers the list
      await page.evaluate(async id => {
        const { selectNote } = await import('/src/lib/stores/appStore.ts' as string);
        selectNote(id);
      }, other.id);

      await expect(app.drawingModal).toBeHidden();
      await expect(app.editorContent).toContainText('Another note entirely');
      const sketches = await storedNote(page, 'Sketches');
      expect(sketches.drawings).toMatchObject([{ id: sketches.references[0], strokes: 2 }]);
      expect(await storedNote(page, 'Another note')).toEqual(other);
    });
  });

  test('a save that fails says so, and keeps the canvas and its strokes', async ({ page }) => {
    const before = await withOneDrawing(page);
    await editButtons(page).click();
    await app.drawStroke(ANOTHER_LINE);
    await page.evaluate(async () => {
      const { attachmentService } = await import('/src/lib/services/attachmentService.ts' as string);
      const prepare = attachmentService.prepareAttachment;
      attachmentService.prepareAttachment = async () => {
        attachmentService.prepareAttachment = prepare;
        throw new Error('No space');
      };
    });
    await app.drawingButton('Done').click();

    await expect(app.drawingModal.getByRole('alert')).toBeVisible();
    await expect(app.drawingButton('Undo')).toBeEnabled();
    expect(await storedNote(page, 'Sketches')).toEqual(before);

    await app.finishDrawing();
    expect((await storedNote(page, 'Sketches')).drawings).toMatchObject([{ strokes: 2 }]);
  });

  test('a drawing whose note became read only goes into a new note', async ({ page }) => {
    const before = await withOneDrawing(page);
    await editButtons(page).click();
    await app.drawStroke(ANOTHER_LINE);
    await page.evaluate(async id => {
      const { noteService } = await import('/src/lib/services/noteService.ts' as string);
      await noteService.lockNote(id);
    }, before.id);
    await app.finishDrawing();

    await expect(page.getByText('your drawing was saved in a new note')).toBeVisible();
    await expect(app.noteListItems).toHaveCount(2);
    expect(await storedNote(page, 'Sketches')).toEqual(before);
    const [made] = await page.evaluate(async id => {
      const { noteService } = await import('/src/lib/services/noteService.ts' as string);
      const { loadDrawing } = await import('/src/lib/services/inkService.ts' as string);
      const notes = (await noteService.getAllNotes()).filter((note: { id: string }) => note.id !== id);
      return Promise.all(notes.map(async (note: { attachments: unknown[] }) => (await loadDrawing(note.attachments[0])).drawing.strokes.length));
    }, before.id);
    expect(made).toBe(2);
  });

  test('text and a drawing over a note that can\'t be read any more go into new notes, once', async ({ page }) => {
    const before = await withOneDrawing(page);
    // Under the hash it had, so that nothing but its text says so
    const content = await page.evaluate(async id => {
      const { cryptoService } = await import('/src/lib/services/crypto.ts' as string);
      const { getDB } = await import('/src/lib/services/db.ts' as string);
      const otherKey = await crypto.subtle.generateKey({ name: 'AES-GCM', length: 256 }, false, ['encrypt']);
      const content = JSON.stringify(await cryptoService.encryptText('by another key', otherKey));
      await getDB().put('notes', { ...await getDB().get('notes', id), content });
      return content;
    }, before.id);
    await editButtons(page).click();
    await app.drawStroke(ANOTHER_LINE);
    await app.finishDrawing();
    await expect(page.getByText('your drawing was saved in a new note')).toBeVisible();

    await app.previewButton.click();
    await app.editorContent.click();
    await page.keyboard.press('ControlOrMeta+End');
    await page.keyboard.type(' typed here');
    await expect(page.getByText('what you were typing was saved as a new note')).toBeVisible();

    const stored = () => page.evaluate(async id => {
      const { noteRepository } = await import('/src/lib/services/noteRepository.ts' as string);
      const { noteService } = await import('/src/lib/services/noteService.ts' as string);
      const { loadDrawing } = await import('/src/lib/services/inkService.ts' as string);
      const notes = (await noteService.getNotesForList()) as { content: string; attachments: unknown[] }[];
      return {
        unreadable: (await noteRepository.getById(id)).content as string,
        made: (await Promise.all(notes.map(async note => ({
          isTyped: note.content.includes('typed here'),
          strokes: (await loadDrawing(note.attachments[0])).drawing.strokes.length as number,
        })))).sort((a, b) => a.strokes - b.strokes),
      };
    }, before.id);
    expect(await stored()).toEqual({ unreadable: content, made: [{ isTyped: true, strokes: 1 }, { isTyped: false, strokes: 2 }] });
  });

  test('text typed just before a drawing is edited stays, in the Visual editor', async ({ page }) => {
    await withOneDrawing(page);
    await app.previewButton.click();
    await page.locator('button[title="Visual"]').click();
    const visual = page.locator('.ProseMirror');
    await expect(editButtons(page)).toHaveCount(1);
    await visual.getByText('Sketches of the shed').click();
    await page.keyboard.press('End');
    await page.keyboard.type(' and roof');
    // Within the autosave's delay
    await editButtons(page).click();
    await app.drawStroke(ANOTHER_LINE);
    await app.finishDrawing();

    const after = await storedNote(page, 'Sketches');
    expect(after.text).toContain('Sketches of the shed and roof');
    expect(after.drawings).toMatchObject([{ id: after.references[0], strokes: 2 }]);
    await expect(visual).toContainText('and roof');
    await expect(visual.locator(`img[data-attachment-url="attachment:${after.references[0]}"]`)).toBeVisible();

    // Nor does undo bring the old drawing back
    await expect(editButtons(page)).toBeFocused();
    await visual.getByText('Sketches of the shed').click();
    await page.keyboard.press('ControlOrMeta+z');
    await page.keyboard.press('ControlOrMeta+z');
    await visual.getByText('Sketches of the shed').click();
    await page.keyboard.press('End');
    await page.keyboard.type(' again');
    await expect(() => storedNote(page, 'again')).toPass();
    const { references, drawings } = await storedNote(page, 'again');
    expect({ references, drawings }).toEqual({ references: after.references, drawings: after.drawings });
  });

  test('can be inserted in the Visual editor', async ({ page }) => {
    await page.locator('button[title="Visual"]').click();
    await expect(page.locator('.ProseMirror')).toContainText('Sketches');
    await app.insertDrawing();
    await app.drawStroke(LINE);
    await app.finishDrawing();
    const note = await storedNote(page, 'Sketches');
    expect(note.references).toHaveLength(1);
    expect(note.drawings).toMatchObject([{ id: note.references[0], strokes: 1 }]);
    await expect(editButtons(page)).toHaveCount(1);

    await page.locator('.ProseMirror').getByText('Sketches').click();
    await page.keyboard.press('ControlOrMeta+z');
    await page.keyboard.type('X');
    await expect(async () => expect((await storedNote(page, 'X')).references).toEqual(note.references)).toPass();
  });

  test('of two drawings, only the one edited changes, wherever the text shows it', async ({ page }) => {
    await app.insertDrawing();
    await app.drawStroke(LINE);
    await app.finishDrawing();
    const [a] = (await storedNote(page, 'Sketches')).references;
    await app.editorContent.click();
    await page.keyboard.press('ControlOrMeta+End');
    await page.keyboard.insertText(`\n\n![twice](attachment:${a})\n\n`);
    await app.insertDrawing();
    await app.drawStroke(LINE);
    await app.finishDrawing();
    const before = await storedNote(page, 'Sketches');
    const b = before.references[2];
    expect(before.references).toEqual([a, a, b]);

    await app.previewButton.click();
    await expect(editButtons(page)).toHaveCount(3);
    await editButtons(page).nth(1).click();
    await app.drawStroke(ANOTHER_LINE);
    await app.finishDrawing();

    const after = await storedNote(page, 'Sketches');
    const [edited] = after.references;
    expect(edited).not.toBe(a);
    expect(after.references).toEqual([edited, edited, b]);
    expect(after.drawings.map(({ id, strokes }) => [id, strokes]).sort()).toEqual([[edited, 2], [b, 1]].sort());
    for (const index of [0, 1, 2]) await expectImageToShow(page, index);
  });

  test('only a drawing this version can read has an edit button', async ({ page }) => {
    const { id } = await withOneDrawing(page);
    await addToNote(page, id, [
      { name: 'picture.ink.png', make: 'picture' },
      { name: 'malformed.ink.png', make: 'malformed' },
      { name: 'newer.ink.png', make: 'newer' },
      { name: 'missing.ink.png', make: 'missing' },
    ]);

    await expect(preview(page).getByText('Made by a newer version of Jottery')).toHaveCount(1);
    await expect(preview(page).getByText("This drawing hasn't synced to this device yet")).toHaveCount(1);
    for (const index of [0, 1, 2, 3]) await expectImageToShow(page, index);
    await expect(editButtons(page)).toHaveCount(1);
  });

  test('a colour of one\'s own can be picked, and is drawn with', async ({ page }) => {
    await app.insertDrawing();
    const custom = app.drawingButton('Custom color');
    await custom.click();
    await expect(customField(page)).toHaveValue('#1a1a1a');

    // The hue first: it shows only once there is some colour
    const hue = (await page.getByRole('slider', { name: 'Hue' }).boundingBox())!;
    await page.mouse.click(hue.x + hue.width / 3, hue.y + hue.height / 2);
    const square = (await colourSquare(page).boundingBox())!;
    await page.mouse.move(square.x + 5, square.y + 5);
    await page.mouse.down();
    await page.mouse.move(square.x + square.width / 2, square.y + 20, { steps: 4 });
    // Past the corner, over the canvas
    await page.mouse.move(square.x + square.width + 60, square.y - 60, { steps: 4 });
    await expect(customField(page)).toHaveValue('#00ff00');
    await page.mouse.up();
    await expect(colourSquare(page)).toBeVisible();
    await expect(custom).toHaveCSS('background-color', 'rgb(0, 255, 0)');
    await expect(app.drawingButton('Undo')).toBeDisabled();

    await customField(page).fill('#336699');
    await expect(colourSquare(page)).toHaveAttribute('aria-valuetext', 'Saturation 67%, Brightness 60%');
    await page.keyboard.press('Enter');
    await expect(customField(page)).toBeHidden();
    await app.drawStroke(LINE);
    await app.finishDrawing();
    const colours = await page.evaluate(async id => {
      const { noteService } = await import('/src/lib/services/noteService.ts' as string);
      const { loadDrawing } = await import('/src/lib/services/inkService.ts' as string);
      const { attachments: [attachment] } = await noteService.getNote(id);
      return (await loadDrawing(attachment)).drawing.strokes.map((stroke: { colour: string }) => stroke.colour);
    }, (await storedNote(page, 'Sketches')).id);
    expect(colours).toEqual(['#336699']);
  });

  test('a locked note shows its drawing without an edit button', async ({ page }) => {
    await withOneDrawing(page);
    await app.openMoreMenu();
    await page.getByRole('button', { name: /Lock note/i }).click();
    await expect(page.getByTestId('btn-insert-drawing')).toBeHidden();
    await expect(editButtons(page)).toHaveCount(0);
    await expectImageToShow(page);
  });
});

test.describe('Drawing on a phone', () => {
  test.use({ viewport: { width: 375, height: 667 }, hasTouch: true, isMobile: true });

  test('fills the screen, and its button leaves room for the rest of the toolbar', async ({ page }) => {
    const app = new JotteryPage(page);
    await app.setup();
    await app.newNoteButton.click();
    await app.editorContent.click();
    await page.keyboard.insertText('Sketches on the way\n\n');

    // Markdown is the default, and has the most buttons
    const width = () => page.locator('#main-content').evaluate(main => [main.scrollWidth, document.documentElement.scrollWidth]);
    await expect(page.getByTestId('btn-insert-drawing')).toBeInViewport({ ratio: 1 });
    await expect(app.moreActionsButton).toBeInViewport({ ratio: 1 });
    expect(await width()).toEqual([375, 375]);

    await app.insertDrawing();
    const modal = await app.drawingModal.boundingBox();
    expect(modal).toEqual({ x: 0, y: 0, width: 375, height: 667 });

    // The colours are behind a button here
    await app.drawingButton('Style').click();
    await app.drawingButton('Red').click();
    await page.keyboard.press('Escape');
    await app.drawStroke(LINE);
    await app.finishDrawing();
    await page.getByTestId('btn-preview').click();
    await expect(editButtons(page)).toBeVisible();
    expect(await width()).toEqual([375, 375]);
    await app.openMoreMenu();
    await expect(page.getByRole('button', { name: /Lock note/i })).toBeInViewport({ ratio: 1 });

    const [drawing] = (await storedNote(page, 'Sketches on the way')).drawings;
    expect(drawing.strokes).toBe(1);
  });

  // The last is a small phone held sideways, where the panel has to scroll
  for (const [width, height] of [[320, 568], [667, 375], [568, 320]]) {
    test(`the colour picker can be reached at ${width}x${height}`, async ({ page }) => {
      const app = new JotteryPage(page);
      await app.setup();
      await app.newNoteButton.click();
      await app.editorContent.click();
      await page.keyboard.insertText('Sketches on the way\n\n');
      await app.insertDrawing();
      await page.setViewportSize({ width, height });

      const isSmall = width < 640;
      await expect(app.drawingButton('Style')).toBeVisible({ visible: isSmall });
      if (isSmall) await app.drawingButton('Style').click();
      await app.drawingButton('Custom color').click();
      const square = colourSquare(page);
      const hue = page.getByRole('slider', { name: 'Hue' });
      for (const control of [square, hue]) {
        await control.scrollIntoViewIfNeeded();
        await expect(control).toBeInViewport({ ratio: 1 });
        // A finger's width at least, and nothing over it
        expect((await control.boundingBox())!.height).toBeGreaterThanOrEqual(44);
        await control.click();
      }
      await square.scrollIntoViewIfNeeded();
      const { x, y, width: across } = (await square.boundingBox())!;
      await page.touchscreen.tap(x + across - 1, y + 1);
      // The very corner, a pixel or so from the purest colour
      await expect(square).toHaveAttribute('aria-valuetext', /^Saturation (99|100)%, Brightness (98|99|100)%$/);
      await expect(customField(page)).toHaveValue(/^#0[0-9a-f]f[c-f]f[c-f]$/);
      await expect(app.drawingButton('Custom color')).toHaveAttribute('aria-pressed', 'true');

      const { panel, page: pageWidth } = await square.evaluate(element => {
        const { left, right, bottom } = element.closest('.ink-popover')!.getBoundingClientRect();
        return { panel: { left, right, bottom }, page: document.documentElement.scrollWidth };
      });
      expect(panel.left).toBeGreaterThanOrEqual(0);
      expect(panel.right).toBeLessThanOrEqual(width);
      expect(panel.bottom).toBeLessThanOrEqual(height);
      expect(pageWidth).toBe(width);
    });
  }
});
