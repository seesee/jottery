import { test, expect, type Page } from '@playwright/test';
import { JotteryPage } from './page-objects';

/**
 * Notes of the Drawing type. What is stored is read through the app's own modules, and no
 * pixels are compared: how strokes look is tested in ink/.
 */

const PASSWORD = 'test-password-123';
const LINE: [number, number][] = [[0.45, 0.3], [0.55, 0.35]];
const ANOTHER_LINE: [number, number][] = [[0.45, 0.45], [0.55, 0.5]];

interface StoredDrawing {
  id: string;
  text: string;
  /** In the order of the text, with the strokes of each */
  pages: { label: string; id: string; strokes: number | string }[];
  /** All that the note lists */
  attachments: string[];
}

/** The Drawing notes that are stored, without the deleted ones */
function storedDrawings(page: Page): Promise<StoredDrawing[]> {
  return page.evaluate(async () => {
    const { noteRepository } = await import('/src/lib/services/noteRepository.ts' as string);
    const { noteService } = await import('/src/lib/services/noteService.ts' as string);
    const { loadDrawing } = await import('/src/lib/services/inkService.ts' as string);
    const { readDrawingNote } = await import('/src/lib/utils/drawingNote.ts' as string);

    const found = [];
    for (const { id } of await noteRepository.getAll()) {
      const note = await noteService.getNote(id);
      if (!note || note.deleted || note.syntaxLanguage !== 'drawing') continue;
      const pages = [];
      for (const { label, attachmentId } of readDrawingNote(note.content).pages) {
        const attachment = note.attachments.find((listed: { id: string }) => listed.id === attachmentId);
        const loaded = attachment ? await loadDrawing(attachment) : { kind: 'missing' };
        pages.push({ label, id: attachmentId, strokes: loaded.drawing?.strokes.length ?? loaded.kind });
      }
      found.push({ id, text: note.content, pages, attachments: note.attachments.map((listed: { id: string }) => listed.id) });
    }
    return found;
  });
}

/** The only one there is */
async function storedDrawing(page: Page): Promise<StoredDrawing> {
  const found = await storedDrawings(page);
  expect(found).toHaveLength(1);
  return found[0];
}

/** Wait until the pages of the only Drawing note have this many strokes each */
async function expectStrokes(page: Page, strokes: (number | string)[]) {
  await expect.poll(async () => (await storedDrawing(page)).pages.map(stored => stored.strokes)).toEqual(strokes);
}

async function unlock(page: Page, app: JotteryPage) {
  const password = page.locator('#password');
  await expect(password).toBeVisible({ timeout: 30000 });
  await password.fill(PASSWORD);
  await password.press('Enter');
  await expect(app.appLoaded.first()).toBeVisible({ timeout: 30000 });
}

const currentPage = (page: Page) => page.locator('[data-testid="drawing-page"][aria-current="page"]');
const pageMenu = (app: JotteryPage, label: string) => app.drawingNoteEditor.getByRole('button', { name: `More: ${label}`, exact: true });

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

    // Now in the editor, once the drawing no longer fills the window
    await page.getByRole('button', { name: 'Back to notes', exact: true }).click();
    await expect(app.newNoteButtonMobile).toBeInViewport({ ratio: 1 });
    await app.newNoteButtonMobile.click();
    await expect(typePicker(page)).toHaveValue('markdown');
    // Nothing lies over the menu button
    expect(await app.hamburgerMenu.evaluate(button => {
      const { left, top, height } = button.getBoundingClientRect();
      return button.contains(document.elementFromPoint(left + 2, top + height / 2));
    })).toBe(true);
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

test.describe('The pages of a Drawing note', () => {
  let app: JotteryPage;

  test.beforeEach(async ({ page }) => {
    app = new JotteryPage(page);
    await app.setup();
  });

  test('New drawing opens a canvas, and the first stroke names the note in the list', async ({ page }) => {
    await app.createDrawing();
    await expect(page.getByTestId('ink-canvas')).toBeVisible();
    // Nothing is saved for just looking
    expect((await storedDrawing(page)).text).toBe('');

    await app.drawStroke(LINE);
    await page.getByRole('button', { name: 'Close note' }).click();
    await expect(app.noteListItems.first()).toContainText(/Drawing .*20\d\d/);
    await expect(app.noteListItems.first()).toContainText('1 page');
    await expectStrokes(page, [1]);
  });

  test('a Drawing note with two pages keeps both after a reload', async ({ page }) => {
    await app.createDrawing();
    await app.drawStroke(LINE);
    await app.addPage();
    await expect(app.pageButtons).toHaveCount(2);
    await expectStrokes(page, [1]);
    await app.drawStroke(LINE);
    await app.drawStroke(ANOTHER_LINE);
    await app.pageButtons.first().click();
    await expectStrokes(page, [1, 2]);
    const before = await storedDrawing(page);
    expect(before.pages[1].label).toBe('Page 2');
    expect(before.attachments.sort()).toEqual(before.pages.map(({ id }) => id).sort());

    await page.reload({ waitUntil: 'domcontentloaded' });
    await unlock(page, app);
    await app.noteListItems.first().click();
    await expect(app.pageButtons).toHaveCount(2);
    await expect(app.pageButtons.first()).toHaveAttribute('aria-current', 'page');
    await app.pageButtons.nth(1).click();
    await expect(app.pageButtons.nth(1)).toHaveAttribute('aria-current', 'page');
    // Each has its picture in the list
    await expect(app.pageButtons.locator('img')).toHaveCount(2);
    // Looking changes nothing
    expect(await storedDrawing(page)).toEqual({ ...before, attachments: expect.arrayContaining(before.attachments) });
  });

  test('leaving the note saves the page being drawn', async ({ page }) => {
    await app.createNote('Somewhere else to go');
    await app.createDrawing();
    await app.drawStroke(LINE);
    await app.noteListItem(/Somewhere else/).click();
    await expect(app.drawingNoteEditor).toBeHidden();
    await expect(app.editorContent).toContainText('Somewhere else to go');
    await expectStrokes(page, [1]);
    // Neither got what belongs to the other
    await expect(app.noteListItem(/Somewhere else/)).toHaveCount(1);
    await expect(app.noteListItems).toHaveCount(2);

    // Also into a new note, and from one drawing to another
    await app.noteListItem(/1 page/).click();
    await app.drawStroke(ANOTHER_LINE);
    await app.createDrawing();
    await expect.poll(async () => (await storedDrawings(page)).map(({ pages }) => pages.map(({ strokes }) => strokes))
      .sort((a, b) => a.length - b.length)).toEqual([[], [2]]);
  });

  test('locking mid-stroke saves the page, and it is there after unlocking', async ({ page }) => {
    await app.createDrawing();
    await app.drawStroke(LINE);
    await app.drawStroke(ANOTHER_LINE, { release: false });
    await page.keyboard.press('Alt+l');
    await expect(page.locator('#password')).toBeVisible();
    await page.mouse.up();
    await unlock(page, app);
    await expectStrokes(page, [2]);
    await app.noteListItems.first().click();
    await expect(app.drawingNoteEditor).toBeVisible();
    await expect(app.pageButtons).toHaveCount(1);
  });

  test('reloading with unsaved strokes asks first', async ({ page }) => {
    const asked: string[] = [];
    let stay = true;
    page.on('dialog', async dialog => {
      asked.push(dialog.type());
      await (stay ? dialog.dismiss() : dialog.accept());
    });
    const reload = () => page.evaluate(() => location.reload()).catch(() => {});

    await app.createDrawing();
    await app.drawStroke(LINE, { release: false });
    await reload();
    await expect.poll(() => asked).toEqual(['beforeunload']);
    await page.mouse.up();
    await expect(app.drawingNoteEditor).toBeVisible();

    // Once it is saved, there is nothing to ask
    await app.addPage();
    await expectStrokes(page, [1]);
    stay = false;
    await page.reload({ waitUntil: 'domcontentloaded' });
    await unlock(page, app);
    expect(asked).toHaveLength(1);
    await expectStrokes(page, [1]);
  });

  test('renaming the drawing changes its title in the list', async ({ page }) => {
    await app.createDrawing();
    await app.drawStroke(LINE);
    await page.getByTestId('drawing-name').fill('Shed [plan]');
    await page.getByTestId('drawing-name').press('Enter');
    await expect(app.noteListItemTitle(/^Shed \[plan\]$/)).toBeVisible();
    await page.getByRole('button', { name: 'Close note' }).click();
    await expectStrokes(page, [1]);
    expect((await storedDrawing(page)).pages[0].label).toBe('Shed [plan]');
  });

  test('deleting a page asks, removes it, and version history can bring it back', async ({ page }) => {
    await app.createDrawing();
    await app.drawStroke(LINE);
    await app.addPage();
    await app.drawStroke(LINE);
    await app.drawStroke(ANOTHER_LINE);

    // Stored by the deletion itself, as earlier versions have to have it
    await pageMenu(app, 'Page 2').click();
    await page.getByRole('button', { name: 'Delete page', exact: true }).click();
    const question = page.getByRole('dialog').filter({ hasText: 'Delete this page?' });
    await question.getByRole('button', { name: 'Cancel' }).click();
    await expect(app.pageButtons).toHaveCount(2);

    await app.drawingNoteEditor.getByRole('button', { name: 'Delete page', exact: true }).click();
    await question.getByRole('button', { name: 'Delete page' }).click();
    await expect(app.pageButtons).toHaveCount(1);
    await expect(currentPage(page)).toHaveCount(1);
    await expectStrokes(page, [1]);

    const history = await app.openVersionHistory();
    await history.getByRole('button', { name: /^v\d+/ }).nth(1).click();
    await history.getByRole('button', { name: /restore/i }).click();
    await page.getByRole('dialog').getByRole('button', { name: /^restore/i }).last().click();
    await expectStrokes(page, [1, 2]);
    await expect(app.pageButtons).toHaveCount(2);
  });

  test('a stroke off the bottom moves to a new page', async ({ page }) => {
    await app.createDrawing();
    await page.getByTestId('ink-canvas').hover();
    await page.mouse.wheel(0, 5000);
    await app.drawStroke([[0.5, 0.1], [0.5, 0.95]], { release: false });
    await page.mouse.up();
    await expect(app.pageButtons).toHaveCount(2);
    await expect(app.pageButtons.nth(1)).toHaveAttribute('aria-current', 'page');
    await expect(app.drawingButton('Undo')).toBeDisabled();
    await expectStrokes(page, [1]);
    await app.drawStroke(LINE);
    await app.pageButtons.first().click();
    await expectStrokes(page, [1, 1]);
  });

  test('the list keys do nothing while drawing', async ({ page }) => {
    await app.createNote('Another note, which J and K would open');
    await app.createDrawing();
    await app.drawStroke(LINE);
    const { id } = await storedDrawing(page);
    for (const key of ['j', 'k', 'p', 'Delete']) await page.keyboard.press(key);
    await expect(app.drawingNoteEditor).toBeVisible();
    await expect(app.drawingButton('Undo')).toBeEnabled();
    await expect(app.noteListItems).toHaveCount(2);

    // Nor from the list of pages, which has keys of its own
    await app.addPage();
    await app.pageButtons.nth(1).focus();
    await page.keyboard.press('ArrowUp');
    await expect(app.pageButtons.first()).toBeFocused();
    for (const key of ['j', 'k', 'p', 'Delete']) await page.keyboard.press(key);
    await page.keyboard.press('Enter');
    await expect(app.pageButtons.first()).toHaveAttribute('aria-current', 'page');
    expect((await storedDrawing(page)).id).toBe(id);
    expect(await page.evaluate(async id => {
      const { noteService } = await import('/src/lib/services/noteService.ts' as string);
      const note = await noteService.getNote(id);
      return [note.pinned, note.deleted];
    }, id)).toEqual([false, false]);
  });

  test('New note does not reuse an empty drawing, and New drawing does', async () => {
    await app.createDrawing();
    await app.newNoteButton.click();
    await expect(app.noteListItems).toHaveCount(2);
    await expect(app.drawingNoteEditor).toBeHidden();
    await app.createDrawing();
    await expect(app.noteListItems).toHaveCount(2);

    // One that is being drawn on isn't empty any more
    await app.drawStroke(LINE);
    await app.createDrawing();
    await expect(app.noteListItems).toHaveCount(3);
  });

  test('a Drawing note is offered whatever languages are enabled', async ({ page }) => {
    await page.evaluate(async () => {
      const { settings } = await import('/src/lib/stores/appStore.ts' as string);
      settings.update((value: object) => ({ ...value, enabledSyntaxLanguages: ['plain'] }));
    });
    await app.newNoteButton.click();
    await expect(typePicker(page).locator('option[value="drawing"]')).toHaveCount(1);
    await app.createDrawing();
    await expect(typePicker(page)).toHaveValue('drawing');
  });

  test('a locked Drawing note cannot be drawn on', async ({ page }) => {
    await app.createDrawing();
    await app.drawStroke(LINE);
    // Locking saves what was drawn first
    await app.openMoreMenu();
    await page.getByRole('button', { name: /Lock Note/i }).click();
    await expect(page.getByTestId('btn-add-page')).toHaveCount(0);
    await expectStrokes(page, [1]);
    const before = await storedDrawing(page);

    await expect(app.drawingButton('Undo')).toHaveCount(0);
    await expect(page.getByTestId('drawing-name')).not.toBeEditable();
    await expect(pageMenu(app, before.pages[0].label)).toHaveCount(0);
    await app.drawStroke(LINE, { release: false });
    await page.mouse.up();
    await page.getByRole('button', { name: 'Close note' }).click();
    await expect(app.drawingNoteEditor).toBeHidden();
    expect(await storedDrawing(page)).toEqual(before);
  });

  test('changing the type of the note keeps what was drawn', async ({ page }) => {
    await app.createDrawing();
    await app.drawStroke(LINE);
    await typePicker(page).selectOption('markdown');
    await expect(app.drawingNoteEditor).toBeHidden();
    await expect(app.editorContent).toContainText('attachment:');
    await typePicker(page).selectOption('drawing');
    await expect(app.pageButtons).toHaveCount(1);
    await expectStrokes(page, [1]);
  });

  test('deleting a note that is being drawn on leaves no copy of it, and its bin has the strokes', async ({ page }) => {
    for (const from of ['menu', 'keyboard']) {
      await app.createDrawing();
      await app.drawStroke(LINE);
      if (from === 'menu') {
        await app.openMoreMenu();
        await page.getByRole('button', { name: /Delete Note/i }).click();
        await page.getByRole('dialog').getByRole('button', { name: 'Delete', exact: true }).click();
      } else {
        // With the focus outside the editor, where the key is the list's
        await page.evaluate(() => (document.activeElement as HTMLElement).blur());
        await page.keyboard.press('Delete');
      }
      await expect(app.noteListItems).toHaveCount(0);
      await expect(app.drawingNoteEditor).toBeHidden();
      expect(await storedDrawings(page)).toEqual([]);
    }
    const binned = await page.evaluate(async () => {
      const { noteRepository } = await import('/src/lib/services/noteRepository.ts' as string);
      return (await noteRepository.getDeleted()).map((note: { attachments: unknown[] }) => note.attachments.length);
    });
    expect(binned).toEqual([1, 1]);
  });

  test('the version kept on leaving has what was just drawn', async ({ page }) => {
    await app.createDrawing();
    await app.drawStroke(LINE);
    await page.getByRole('button', { name: 'Close note' }).click();
    await expectStrokes(page, [1]);
    const { id, attachments } = await storedDrawing(page);
    await expect.poll(() => page.evaluate(async id => {
      const { versionRepository } = await import('/src/lib/services/versionRepository.ts' as string);
      return (await versionRepository.getVersionsForNote(id)).map((version: { attachments?: { id: string }[] }) =>
        (version.attachments ?? []).map(attachment => attachment.id));
    }, id)).toContainEqual(attachments);
  });

  test('a change of layout keeps what was drawn', async ({ page }) => {
    await app.createDrawing();
    await app.drawStroke(LINE);
    await page.evaluate(async () => {
      const { settings } = await import('/src/lib/stores/appStore.ts' as string);
      settings.update((value: object) => ({ ...value, layoutMode: 'mobile' }));
    });
    await expect(page.getByTestId('btn-hamburger-menu')).toBeVisible();
    await expectStrokes(page, [1]);
  });

  test('a page that could not be saved on leaving is still there to save', async ({ page }) => {
    await app.createNote('Somewhere else to go');
    await app.createDrawing();
    await page.evaluate(async () => {
      const { attachmentRepository } = await import('/src/lib/services/attachmentRepository.ts' as string);
      const store = attachmentRepository.storeBlob;
      attachmentRepository.storeBlob = () => Promise.reject(new Error('No room'));
      (window as unknown as { makeRoom: () => void }).makeRoom = () => { attachmentRepository.storeBlob = store; };
    });
    await app.drawStroke(LINE);

    // The page stays open if it can
    await page.getByTestId('btn-add-page').click();
    await expect(app.drawingNoteEditor.getByRole('alert')).toBeVisible();
    await expect(app.pageButtons).toHaveCount(1);

    await app.noteListItem(/Somewhere else/).click();
    await expect(app.drawingModal).toBeVisible();
    await expect(app.drawingModal.getByRole('alert')).toBeVisible();
    await page.evaluate(() => (window as unknown as { makeRoom: () => void }).makeRoom());
    await app.finishDrawing();
    await expectStrokes(page, [1]);
    await expect(app.noteListItems).toHaveCount(2);
  });

  test('a page whose picture is missing is shown as such, and opens once it arrives', async ({ page }) => {
    await app.createDrawing();
    await app.drawStroke(LINE);
    await app.addPage();
    await app.drawStroke(LINE);
    await app.pageButtons.first().click();
    await expectStrokes(page, [1, 1]);
    await page.getByRole('button', { name: 'Close note' }).click();
    await page.evaluate(async () => {
      const { attachmentRepository } = await import('/src/lib/services/attachmentRepository.ts' as string);
      const { noteRepository } = await import('/src/lib/services/noteRepository.ts' as string);
      const { noteService } = await import('/src/lib/services/noteService.ts' as string);
      const [{ id }] = await noteRepository.getAll();
      const { data } = (await noteService.getNote(id)).attachments[0];
      const blob = await attachmentRepository.getBlob(data);
      await attachmentRepository.deleteBlob(data);
      (window as unknown as { arrive: () => Promise<void> }).arrive = async () => {
        const { arrivedAttachments } = await import('/src/lib/stores/appStore.ts' as string);
        await attachmentRepository.storeBlob(data, blob);
        arrivedAttachments.set(new Set([data]));
      };
    });
    const { text } = await storedDrawing(page);
    await app.noteListItems.first().click();
    await expect(page.getByTestId('drawing-page-notice')).toContainText("hasn't synced");
    await expect(page.getByTestId('ink-canvas')).toHaveCount(0);

    await page.evaluate(() => (window as unknown as { arrive: () => Promise<void> }).arrive());
    await expect(page.getByTestId('ink-canvas')).toBeVisible();
    expect((await storedDrawing(page)).text).toBe(text);
  });
});

test('at 375 px the page bar and the tools are on screen', async ({ page }) => {
  await page.setViewportSize({ width: 375, height: 667 });
  const app = new JotteryPage(page);
  await app.setup();
  await app.createDrawing();
  const button = (name: string) => app.drawingNoteEditor.getByRole('button', { name, exact: true });

  await expect(page.getByTestId('drawing-page-position')).toHaveText('Page 1 of 1');
  for (const control of [page.getByTestId('drawing-name'), button('Previous page'), button('Next page'), button('Add page'), app.drawingButton('Undo'), app.drawingButton('Pen')]) {
    await expect(control).toBeInViewport({ ratio: 1 });
  }
  const canvas = await page.getByTestId('ink-canvas').boundingBox();
  expect(canvas?.width).toBe(375);
  // Room to draw, down to the edge of the screen
  expect(canvas?.height).toBeGreaterThan(300);

  await app.drawStroke(LINE);
  await app.addPage();
  await expect(page.getByTestId('drawing-page-position')).toHaveText('Page 2 of 2');
  await app.drawStroke(LINE);
  await button('Previous page').click();
  await expect(page.getByTestId('drawing-page-position')).toHaveText('Page 1 of 2');
  await expectStrokes(page, [1, 1]);
});

/** Keep what a page is saved with from being stored, until `release` */
async function holdSaves(page: Page) {
  await page.evaluate(async () => {
    const { attachmentService } = await import('/src/lib/services/attachmentService.ts' as string);
    const prepare = attachmentService.prepareAttachment.bind(attachmentService);
    const gate = { held: 0, open: () => {} };
    const opened = new Promise<void>(resolve => { gate.open = resolve; });
    attachmentService.prepareAttachment = async (file: File) => {
      gate.held++;
      await opened;
      return prepare(file);
    };
    Object.assign(window, { gate });
  });
  const gate = () => page.evaluate(() => (window as unknown as { gate: { held: number } }).gate.held);
  return {
    whenHeld: () => expect.poll(gate).toBeGreaterThan(0),
    release: () => page.evaluate(() => (window as unknown as { gate: { open: () => void } }).gate.open()),
  };
}

/** Have no page be stored any more */
const refuseSaves = (page: Page) => page.evaluate(async () => {
  const { attachmentService } = await import('/src/lib/services/attachmentService.ts' as string);
  attachmentService.prepareAttachment = () => Promise.reject(new Error('No room'));
});

/** Strokes in all the Drawing notes together */
const strokesStored = async (page: Page) => (await storedDrawings(page))
  .flatMap(({ pages }) => pages.map(({ strokes }) => Number(strokes))).reduce((sum, strokes) => sum + strokes, 0);

test.describe('A Drawing note left while it is being saved', () => {
  let app: JotteryPage;

  test.beforeEach(async ({ page }) => {
    app = new JotteryPage(page);
    await app.setup();
    await app.createNote('Somewhere else to go');
  });

  test('coming straight back shows the page that was still being saved', async ({ page }) => {
    await app.createDrawing();
    await app.drawStroke(LINE);
    await app.addPage();
    await expectStrokes(page, [1]);
    const saves = await holdSaves(page);
    await app.drawStroke(LINE);
    await app.noteListItem(/Somewhere else/).click();
    await expect(app.drawingNoteEditor).toBeHidden();
    await app.noteListItem(/1 page/).click();
    await saves.whenHeld();
    await saves.release();
    await expect(app.pageButtons).toHaveCount(2);
    await expectStrokes(page, [1, 1]);
  });

  test('coming straight back to a page and drawing on it makes no second one', async ({ page }) => {
    await app.createDrawing();
    await app.drawStroke(LINE);
    await app.addPage();
    await app.pageButtons.first().click();
    await expectStrokes(page, [1]);
    const saves = await holdSaves(page);
    await app.drawStroke(ANOTHER_LINE);
    await app.noteListItem(/Somewhere else/).click();
    await expect(app.drawingNoteEditor).toBeHidden();
    await app.noteListItem(/1 page/).click();
    await saves.whenHeld();
    // As soon as there is a canvas, whether or not the save has ended
    const canvas = page.getByTestId('ink-canvas');
    if (await canvas.isVisible()) await app.drawStroke([[0.4, 0.7], [0.6, 0.7]]);
    await saves.release();
    await expect(canvas).toBeVisible();
    await app.drawStroke([[0.4, 0.6], [0.6, 0.6]]);
    await page.getByRole('button', { name: 'Close note' }).click();
    await expectStrokes(page, [3]);
    await expect(page.getByText('changed elsewhere')).toHaveCount(0);
  });

  test('coming straight back to a text note shows what was still being saved', async ({ page }) => {
    await app.createNote('Another text to go on with');
    await page.evaluate(async () => {
      const { noteService } = await import('/src/lib/services/noteService.ts' as string);
      const update = noteService.updateNote.bind(noteService);
      const opened = new Promise<void>(resolve => Object.assign(window, { release: resolve }));
      noteService.updateNote = async (...args: unknown[]) => {
        await opened;
        return update(...args);
      };
    });
    await app.editorContent.click();
    await page.keyboard.press('ControlOrMeta+End');
    await page.keyboard.insertText(' and the last words');
    await app.noteListItem(/Somewhere else/).click();
    await expect(app.editorContent).toContainText('Somewhere else');
    await app.noteListItem(/Another text/).click();
    await expect(app.editorContent).toContainText('Another text');
    await page.evaluate(() => (window as unknown as { release: () => void }).release());
    await expect(app.editorContent).toContainText('and the last words');
  });
});

test.describe('Keys after a change to the pages', () => {
  const changes: Record<string, (app: JotteryPage, page: Page) => Promise<void>> = {
    'deleting a page': async (app, page) => {
      await pageMenu(app, 'Page 2').click();
      await app.drawingNoteEditor.getByRole('button', { name: 'Delete page', exact: true }).click();
      await page.getByRole('dialog').getByRole('button', { name: 'Delete page' }).click();
      await expect(page.getByRole('dialog')).toHaveCount(0);
    },
    'not deleting a page': async (app, page) => {
      await pageMenu(app, 'Page 2').click();
      await app.drawingNoteEditor.getByRole('button', { name: 'Delete page', exact: true }).click();
      await page.getByRole('dialog').getByRole('button', { name: 'Cancel' }).click();
      await expect(page.getByRole('dialog')).toHaveCount(0);
    },
    'moving a page': async (app) => {
      await pageMenu(app, 'Page 2').click();
      await app.drawingNoteEditor.getByRole('button', { name: 'Move page up' }).click();
      await expect(app.pageButtons.first()).toHaveAccessibleName(/Page 2$/);
    },
    'renaming a page': async (app, page) => {
      await pageMenu(app, 'Page 2').click();
      await app.drawingNoteEditor.getByRole('button', { name: 'Rename page', exact: true }).click();
      await page.keyboard.insertText('Roof');
      await page.keyboard.press('Enter');
      await expect(app.pageButtons.nth(1)).toHaveAccessibleName(/Roof$/);
    },
    'adding a page': async (app) => {
      await app.addPage();
    },
    'closing the menu of a page': async (app, page) => {
      await pageMenu(app, 'Page 2').click();
      await app.drawingNoteEditor.getByRole('button', { name: 'Rename page', exact: true }).focus();
      await page.keyboard.press('Escape');
      await expect(page.getByTestId('drawing-page-menu')).toHaveCount(0);
    },
  };

  for (const [name, change] of Object.entries(changes)) {
    test(`after ${name} they still don't act on the note`, async ({ page }) => {
      const app = new JotteryPage(page);
      await app.setup();
      await app.createNote('Another note, which the arrows would open');
      await app.createDrawing();
      await app.drawStroke(LINE);
      await app.addPage();
      await app.drawStroke(LINE);
      await app.pageButtons.first().click();
      await expectStrokes(page, [1, 1]);

      await change(app, page);
      // At once, and once all is done
      for (let i = 0; i < 2; i++) {
        for (const key of ['Delete', 'p', 'ArrowDown']) await page.keyboard.press(key);
        await expect(app.drawingNoteEditor).toHaveAttribute('aria-busy', 'false');
        await expect.poll(() => page.evaluate(() => !!document.activeElement?.closest('[data-testid="drawing-note-editor"]'))).toBe(true);
      }
      await expect(app.drawingNoteEditor).toBeVisible();
      await expect(app.noteListItems).toHaveCount(2);
      expect(await page.evaluate(async () => {
        const { noteRepository } = await import('/src/lib/services/noteRepository.ts' as string);
        return (await noteRepository.getAll()).some((note: { pinned: boolean; deleted: boolean }) => note.pinned || note.deleted);
      })).toBe(false);
    });
  }

  test('the pen is at hand in a new drawing', async ({ page }) => {
    const app = new JotteryPage(page);
    await app.setup();
    await app.createDrawing();
    await expect.poll(() => page.evaluate(() => !!document.activeElement?.closest('[data-testid="ink-canvas"]'))).toBe(true);
  });
});

test.describe('A Drawing note on a small screen', () => {
  for (const [width, height, least] of [[375, 667, 467], [667, 375, 230], [844, 390, 245], [320, 568, 350]]) {
    test(`the drawing fills the window at ${width}x${height}, and Back saves it`, async ({ page }) => {
      await page.setViewportSize({ width, height });
      const app = new JotteryPage(page);
      await app.setup();
      if (await app.newDrawingButton.isVisible()) {
        await app.newDrawingButton.click();
      } else {
        await app.hamburgerMenu.click();
        await page.getByTestId('btn-new-drawing-menu').click();
      }
      const box = async () => (await page.getByTestId('ink-canvas').boundingBox()) ?? { x: -1, y: -1, width: 0, height: 0 };
      await expect.poll(async () => (await box()).height).toBeGreaterThanOrEqual(least);
      const { x, y, width: across, height: down } = await box();
      expect([x, across, y + down]).toEqual([0, width, height]);

      const button = (name: string | RegExp) => app.drawingNoteEditor.getByRole('button', { name, exact: true });
      const back = button('Back to notes');
      const controls = [back, page.getByTestId('drawing-name'), button('Previous page'), button('Next page'), button('Add page'), button(/^More: /),
        page.getByTestId('drawing-page-position'), app.drawingButton('Undo'), app.drawingButton('Pen')];
      for (const control of controls) await expect(control).toBeInViewport({ ratio: 1 });
      const name = await page.getByTestId('drawing-name').boundingBox();
      expect(name?.width).toBeGreaterThan(70);

      // What it covers is out of reach of Tab, too
      for (let i = 0; i < 30; i++) {
        await page.keyboard.press('Tab');
        expect(await page.evaluate(() => {
          const { activeElement } = document;
          const isInside = !activeElement || activeElement === document.body || !!activeElement.closest('[data-testid="drawing-note-editor"]');
          return isInside ? null : activeElement.outerHTML.slice(0, 200);
        })).toBeNull();
      }

      // The tags, the pin and the type are a step away
      await button(/^More: /).click();
      await button('Note details').click();
      await expect(typePicker(page)).toBeInViewport({ ratio: 1 });
      await typePicker(page).focus();
      await expect(typePicker(page)).toBeFocused();
      await button('Full window').click();
      await expect.poll(async () => (await box()).height).toBeGreaterThanOrEqual(least);

      await app.drawStroke(LINE);
      await back.click();
      await expect(app.drawingNoteEditor).toBeHidden();
      await expect(app.noteListItem(/1 page/)).toBeVisible();
      await expectStrokes(page, [1]);
      await app.noteListItem(/1 page/).click();
      await expect(page.getByTestId('ink-canvas')).toBeVisible();
    });
  }
});

test.describe('Drawing while a page is being saved', () => {
  let app: JotteryPage;

  test.beforeEach(async ({ page }) => {
    app = new JotteryPage(page);
    await app.setup();
    await app.createDrawing();
  });

  const quick = async (page: Page, count: number) => {
    const box = await page.getByTestId('ink-canvas').boundingBox();
    if (!box) throw new Error('No canvas on screen');
    for (let i = 0; i < count; i++) {
      const [x, y] = [box.x + box.width * (0.3 + i * 0.04), box.y + box.height * 0.2];
      await page.mouse.move(x, y);
      await page.mouse.down();
      await page.mouse.move(x + 8, y + 30, { steps: 2 });
      await page.mouse.up();
    }
  };
  const writeOffTheBottom = async (page: Page) => {
    await page.getByTestId('ink-canvas').hover();
    await page.mouse.wheel(0, 5000);
    await app.drawStroke([[0.5, 0.1], [0.5, 0.95]], { release: false });
    await page.mouse.up();
  };

  test('quick strokes after writing off the bottom are all kept', async ({ page }) => {
    await writeOffTheBottom(page);
    await quick(page, 8);
    await expect(app.pageButtons).toHaveCount(2);
    await expect(app.pageButtons.nth(1)).toHaveAttribute('aria-current', 'page');
    await expect(app.drawingNoteEditor).toHaveAttribute('aria-busy', 'false');
    await page.getByRole('button', { name: 'Close note' }).click();
    await expect.poll(() => strokesStored(page)).toBe(9);
  });

  test('strokes made during a slow page change are kept, and a stroke under way is not cut', async ({ page }) => {
    const saves = await holdSaves(page);
    await writeOffTheBottom(page);
    await saves.whenHeld();
    await quick(page, 3);
    await app.drawStroke([[0.3, 0.6], [0.4, 0.6]], { release: false });
    await saves.release();
    await expectStrokes(page, [1]);
    // The page waits for the pen
    await expect(app.pageButtons.first()).toHaveAttribute('aria-current', 'page');
    await page.mouse.up();
    await expect(app.pageButtons.nth(1)).toHaveAttribute('aria-current', 'page');
    await expectStrokes(page, [5]);
  });

  test('a stroke made while a note locked elsewhere is being saved is kept with the rest', async ({ page }) => {
    await app.drawStroke(LINE);
    await app.addPage();
    await expectStrokes(page, [1]);
    await app.drawStroke(LINE);
    const saves = await holdSaves(page);
    await page.evaluate(async () => {
      const { noteService } = await import('/src/lib/services/noteService.ts' as string);
      const { noteRepository } = await import('/src/lib/services/noteRepository.ts' as string);
      const { updateNoteInStoreAndSearch } = await import('/src/lib/stores/storeHelpers.ts' as string);
      const [{ id }] = await noteRepository.getAll();
      await noteService.lockNote(id);
      updateNoteInStoreAndSearch(await noteService.getNote(id));
    });
    await saves.whenHeld();
    await quick(page, 1);
    await saves.release();
    await expect(page.getByText('saved in a new note')).toBeVisible();
    await expect.poll(() => strokesStored(page)).toBe(3);
    await expect(app.drawingButton('Pen')).toHaveCount(0);
  });
});

test.describe('A page that cannot be saved', () => {
  let app: JotteryPage;
  const reason = /couldn't be saved/;

  test.beforeEach(async ({ page }) => {
    app = new JotteryPage(page);
    await app.setup();
    await app.createDrawing();
    await app.drawStroke(LINE);
    await app.addPage();
    await expectStrokes(page, [1]);
    await app.pageButtons.first().click();
    await expect(app.pageButtons.first()).toHaveAttribute('aria-current', 'page');
    await refuseSaves(page);
    await app.drawStroke(ANOTHER_LINE);
  });

  test('can be deleted, and the question says what is lost', async ({ page }) => {
    await app.drawingNoteEditor.getByRole('button', { name: /^More: Drawing/ }).click();
    await app.drawingNoteEditor.getByRole('button', { name: 'Delete page', exact: true }).click();
    const question = page.getByRole('dialog');
    await expect(question).toContainText('will be lost');
    await question.getByRole('button', { name: 'Cancel' }).click();
    await expect(app.drawingButton('Undo')).toBeEnabled();

    await app.drawingNoteEditor.getByRole('button', { name: 'Delete page', exact: true }).click();
    await question.getByRole('button', { name: 'Delete page' }).click();
    await expect.poll(async () => (await storedDrawing(page)).pages).toEqual([]);
    await expect(app.drawingButton('Undo')).toBeDisabled();
  });

  test('goes with its note, and the question says what is lost', async ({ page }) => {
    await app.openMoreMenu();
    await page.getByRole('button', { name: /Delete Note/i }).click();
    const question = page.getByRole('dialog');
    await expect(question).toContainText('will be lost');
    await question.getByRole('button', { name: 'Delete', exact: true }).click();
    await expect(app.noteListItems).toHaveCount(0);
    await expect(app.drawingNoteEditor).toBeHidden();
    await expect(page.getByRole('dialog')).toHaveCount(0);
    expect(await storedDrawings(page)).toEqual([]);
  });

  test('stops what would lose it, which says why', async ({ page }) => {
    const toast = page.getByRole('alert').filter({ hasText: reason });
    const dismissAll = () => page.evaluate(async () => {
      const { toast } = await import('/src/lib/utils/toast.svelte.ts' as string);
      toast.clear();
    });
    const refused: Record<string, () => Promise<void>> = {
      'New note': () => app.newNoteButton.click(),
      'Delete in the list': async () => {
        await page.evaluate(() => (document.activeElement as HTMLElement).blur());
        await page.keyboard.press('Delete');
      },
      Archive: async () => {
        await app.openMoreMenu();
        await page.getByRole('button', { name: /^\S*\s*Archive$/ }).last().click();
      },
    };
    for (const act of Object.values(refused)) {
      await app.drawingNoteEditor.getByRole('alert').getByRole('button', { name: 'Close' }).click({ timeout: 500 }).catch(() => {});
      await dismissAll();
      await act();
      await expect(toast.and(page.locator('[data-testid="drawing-note-editor"] *'))).toHaveCount(1);
      await expect(page.locator('[aria-live="polite"]').getByText(reason)).toBeVisible();
      await expect(app.noteListItems).toHaveCount(1);
      await expect(app.drawingButton('Undo')).toBeEnabled();
    }
  });
});
