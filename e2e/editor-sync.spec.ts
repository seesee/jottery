import { test, expect, type Page } from '@playwright/test';
import { JotteryPage } from './page-objects';

/**
 * The open editor holds its own copy of the note. It used to ignore a pull, so the
 * next keystroke autosaved the old text over the newer note.
 */

const ENDPOINT = 'https://sync.example.test';
const PULLED = 'Pulled from another device';
const TYPED = ' typed here';

type PageModules = {
  noteId: string;
  contentHash: string;
};

/**
 * What the next pull returns, and what happens before it is answered. A server that has
 * `deleted` a note skips a push of it.
 */
type Pull = { notes: unknown[]; deleted?: { id: string; deletedAt: string }; meanwhile?: () => Promise<void> };

/** Answer as a sync server would, with whatever the test wants the next pull to return. */
async function fakeServer(page: Page, pull: Pull) {
  await page.route(`${ENDPOINT}/**`, async route => {
    const request = route.request();
    const headers = {
      'Access-Control-Allow-Origin': '*',
      'Access-Control-Allow-Headers': '*',
      'Access-Control-Allow-Methods': '*',
    };

    if (request.method() === 'OPTIONS') {
      return route.fulfill({ status: 204, headers });
    }
    if (request.url().endsWith('/sync/push')) {
      const body = request.postDataJSON() as { notes: Array<{ id: string }> };
      if (pull.deleted) {
        return route.fulfill({ status: 200, headers, json: { accepted: [], rejected: [], skippedDeleted: body.notes.map(note => note.id) } });
      }
      const accepted = body.notes.map(note => ({ id: note.id, serverVersion: 2, syncedAt: new Date().toISOString() }));
      return route.fulfill({ status: 200, headers, json: { accepted, rejected: [] } });
    }
    if (request.url().endsWith('/sync/pull')) {
      await pull.meanwhile?.();
      const notes = pull.notes;
      pull.notes = [];
      return route.fulfill({ status: 200, headers, json: { notes, deletions: pull.deleted ? [pull.deleted] : [], attachments: [], versions: [], syncedAt: new Date().toISOString() } });
    }
    return route.fulfill({ status: 200, headers, json: { serverTime: new Date().toISOString(), version: '1', pendingNotes: 0, totalNotes: 0 } });
  });
}

/** Turn sync on through the app's own modules. */
async function configureSync(page: Page): Promise<void> {
  await page.evaluate(async endpoint => {
    const { syncRepository } = await import('/src/lib/services/syncRepository.ts' as string);
    const { settingsRepository } = await import('/src/lib/services/settingsRepository.ts' as string);
    const { cryptoService } = await import('/src/lib/services/crypto.ts' as string);
    const { keyManager } = await import('/src/lib/services/keyManager.ts' as string);

    await syncRepository.updateMetadata({
      apiKey: JSON.stringify(await cryptoService.encryptText('key', keyManager.getMasterKey().key)),
      clientId: 'client',
      syncEnabled: true,
      syncEndpoint: endpoint,
    });
    await settingsRepository.update({ syncEnabled: true, syncEndpoint: endpoint });
  }, ENDPOINT);
}

/** The stored note's id and hash. */
async function noteDetails(page: Page): Promise<PageModules> {
  return page.evaluate(async () => {
    const { noteRepository } = await import('/src/lib/services/noteRepository.ts' as string);
    const [note] = await noteRepository.getAll();
    return { noteId: note.id, contentHash: note.contentHash };
  });
}

/** The note as another device would have pushed it: a new version of this one. */
async function remoteVersion(page: Page, local: PageModules, text: string) {
  return page.evaluate(async ({ local, text }) => {
    const { cryptoService } = await import('/src/lib/services/crypto.ts' as string);
    const { keyManager } = await import('/src/lib/services/keyManager.ts' as string);
    const now = new Date().toISOString();
    const hash = 'ZmFrZS1yZW1vdGUtaGFzaC1mb3ItdGhpcy1ub3RlLWFiYw==';
    return {
      id: local.noteId, createdAt: now, modifiedAt: now,
      content: JSON.stringify(await cryptoService.encryptText(text, keyManager.getMasterKey().key)),
      tags: [], attachments: [], pinned: false, archived: false, deleted: false, version: 3,
      syntaxLanguage: 'plain', wordWrap: true,
      contentHash: hash, parentHash: local.contentHash, hashChain: [hash, local.contentHash],
    };
  }, { local, text });
}

function syncNow(page: Page) {
  return page.evaluate(async () => {
    const { syncService } = await import('/src/lib/services/syncService.ts' as string);
    return syncService.syncNow();
  });
}

async function storedNote(page: Page, noteId: string) {
  return page.evaluate(async id => {
    const { noteRepository } = await import('/src/lib/services/noteRepository.ts' as string);
    const { cryptoService } = await import('/src/lib/services/crypto.ts' as string);
    const { keyManager } = await import('/src/lib/services/keyManager.ts' as string);
    const note = await noteRepository.getById(id);
    return {
      text: await cryptoService.decryptText(JSON.parse(note.content), keyManager.getMasterKey().key),
      needsSync: note.needsSync,
    };
  }, noteId);
}

test.describe('The open editor and a pull', () => {
  let app: JotteryPage;

  let local: PageModules;
  let pull: Pull;

  test.beforeEach(async ({ page }) => {
    app = new JotteryPage(page);
    await app.setup();
    await app.createNote('Original text of the note');
    await page.waitForTimeout(1500); // Let the autosave finish, so the editor is clean

    // A page is limited to the sync server its vault had when it was unlocked, so
    // the server is configured first and the app then opened again, as a user would
    pull = { notes: [] };
    await fakeServer(page, pull);
    await configureSync(page);
    await page.reload({ waitUntil: 'domcontentloaded' });
    const password = page.locator('#password');
    await expect(password).toBeVisible({ timeout: 30000 });
    await password.fill('test-password-123');
    await password.press('Enter');
    await app.noteListItems.first().click();
    await expect(app.editorContent).toContainText('Original text of the note', { timeout: 30000 });

    // The sync that runs at unlock has pushed the note; read it as it now stands
    await expect.poll(async () => (await storedNote(page, (await noteDetails(page)).noteId)).needsSync, { timeout: 15000 }).toBe(false);
    local = await noteDetails(page);
  });

  test('a clean editor shows the pulled text, and leaves the note alone', async ({ page }) => {
    pull.notes = [await remoteVersion(page, local, PULLED)];

    await syncNow(page);

    await expect(app.editorContent).toContainText(PULLED, { timeout: 5000 });

    await page.waitForTimeout(1500); // Longer than the autosave delay
    expect(await storedNote(page, local.noteId)).toEqual({ text: PULLED, needsSync: false });
  });

  test('the next keystroke builds on the pulled text', async ({ page }) => {
    pull.notes = [await remoteVersion(page, local, PULLED)];
    await syncNow(page);
    await expect(app.editorContent).toContainText(PULLED, { timeout: 5000 });

    await app.editorContent.click();
    await page.keyboard.press('ControlOrMeta+End');
    await page.keyboard.type(TYPED);

    await expect.poll(async () => (await storedNote(page, local.noteId)).text, { timeout: 5000 }).toBe(PULLED + TYPED);
  });

  test('typing goes on in a new note if this one was locked elsewhere, which stays in the list', async ({ page }) => {
    await app.editorContent.click();
    await page.keyboard.press('ControlOrMeta+End');
    await page.keyboard.type(TYPED);
    await page.evaluate(async id => {
      const { noteService } = await import('/src/lib/services/noteService.ts' as string);
      await noteService.lockNote(id);
    }, local.noteId);

    await expect(page.getByText('saved as a new note')).toBeVisible({ timeout: 5000 });
    await page.keyboard.type(' and more');

    await expect(app.editorContent).toContainText(`Original text of the note${TYPED} and more`);
    await expect(app.noteListItems).toHaveCount(2);
    expect((await storedNote(page, local.noteId)).text).toBe('Original text of the note');
  });

  test('the new note is shown also if the old one can\'t be read then', async ({ page }) => {
    await app.editorContent.click();
    await page.keyboard.press('ControlOrMeta+End');
    await page.keyboard.type(TYPED);
    await page.evaluate(async id => {
      const { noteService } = await import('/src/lib/services/noteService.ts' as string);
      const { createNote, getNote } = noteService;
      let isMade = false;
      noteService.createNote = async (...args: unknown[]) => { const made = await createNote.apply(noteService, args); isMade = true; return made; };
      noteService.getNote = async (wanted: string) => {
        if (isMade && wanted === id) throw new Error('storage');
        return getNote.call(noteService, wanted);
      };
      await noteService.lockNote(id);
    }, local.noteId);

    await expect(page.getByText('saved as a new note')).toBeVisible({ timeout: 5000 });
    await expect(app.noteListItems).toHaveCount(2);
    await expect(page.getByText('couldn\'t be saved')).toHaveCount(0);
    await expect(app.editorContent).toContainText(`Original text of the note${TYPED}`);
  });

  test.describe('of a deletion', () => {
    const type = async (page: Page, text: string) => {
      await app.editorContent.click();
      await page.keyboard.press('ControlOrMeta+End');
      await page.keyboard.type(text);
    };

    test('keeps the note being typed in', async ({ page }) => {
      pull.deleted = { id: local.noteId, deletedAt: new Date().toISOString() };
      await type(page, TYPED);
      await syncNow(page);

      expect(await storedNote(page, local.noteId)).toEqual({ text: `Original text of the note${TYPED}`, needsSync: true });
      await expect(app.editorContent).toContainText(TYPED);
    });

    test('typing goes on in a new note if it has gone', async ({ page }) => {
      await type(page, TYPED);
      await page.evaluate(async id => {
        const { noteRepository } = await import('/src/lib/services/noteRepository.ts' as string);
        await noteRepository.permanentDelete(id);
      }, local.noteId);

      await expect(page.getByText('saved as a new note')).toBeVisible({ timeout: 5000 });
      await page.keyboard.type(' and more');

      const whole = `Original text of the note${TYPED} and more`;
      await expect(app.editorContent).toContainText(whole);
      await expect.poll(async () => {
        const { noteId } = await noteDetails(page);
        return noteId !== local.noteId && (await storedNote(page, noteId)).text;
      }, { timeout: 5000 }).toBe(whole);
      await expect(app.noteListItems).toHaveCount(1);
    });
  });

  test.describe('of a copy that this vault can\'t read', () => {
    const whole = `Original text of the note${TYPED}`;
    const savedAsNew = (page: Page) => expect(page.getByText('saved as a new note')).toBeVisible({ timeout: 5000 });

    async function unreadableVersion(page: Page) {
      const version = await remoteVersion(page, local, PULLED);
      const content = await page.evaluate(async () => {
        const { cryptoService } = await import('/src/lib/services/crypto.ts' as string);
        const otherKey = await crypto.subtle.generateKey({ name: 'AES-GCM', length: 256 }, false, ['encrypt']);
        return JSON.stringify(await cryptoService.encryptText('by another key', otherKey));
      });
      return { ...version, content };
    }

    async function type(page: Page) {
      await app.editorContent.click();
      await page.keyboard.press('ControlOrMeta+End');
      await page.keyboard.type(TYPED);
    }

    /** Put the copy in place of the note, which the open editor doesn't hear of, and type */
    async function typeOverIt(page: Page): Promise<string> {
      const { content, contentHash } = await unreadableVersion(page);
      await page.evaluate(async ({ id, change }) => {
        const { getDB } = await import('/src/lib/services/db.ts' as string);
        await getDB().put('notes', { ...await getDB().get('notes', id), ...change });
      }, { id: local.noteId, change: { content, contentHash } });
      await type(page);
      return content;
    }

    /** What was typed is in one new note, and the copy is as it came */
    async function expectBoth(page: Page, unreadable: string) {
      const rows = () => page.evaluate(async () => {
        const { noteRepository } = await import('/src/lib/services/noteRepository.ts' as string);
        return (await noteRepository.getAll()).map((note: { id: string; content: string }) => ({ id: note.id, content: note.content }));
      });
      await expect.poll(async () => (await rows()).length, { timeout: 5000 }).toBe(2);
      const stored = await rows();
      expect(stored.find(({ id }) => id === local.noteId)?.content).toBe(unreadable);
      const made = stored.find(({ id }) => id !== local.noteId)!;
      expect((await storedNote(page, made.id)).text).toBe(whole);
    }

    test('what was typed while it came stays in its note, as does what is typed after, and the person is told', async ({ page }) => {
      pull.notes = [await unreadableVersion(page)];
      pull.meanwhile = async () => {
        pull.meanwhile = undefined;
        await type(page);
      };
      await syncNow(page);

      await page.keyboard.type(' and more');
      await expect(app.editorContent).toContainText(`${whole} and more`);
      await expect.poll(async () => (await storedNote(page, local.noteId)).text, { timeout: 5000 }).toBe(`${whole} and more`);
      await expect(app.noteListItems).toHaveCount(1);
      await expect(page.getByText('saved as a new note')).toHaveCount(0);
      await expect(page.getByRole('button', { name: /resolve/i })).toHaveCount(0);

      await app.openSettings();
      await app.dialog.first().getByText('Sync', { exact: true }).first().click();
      await expect(page.getByTestId('account-card-outOfStep')).toContainText('Synced, but not everything is in step');
    });

    test('typing goes on in the new note after an autosave', async ({ page }) => {
      const unreadable = await typeOverIt(page);
      await savedAsNew(page);
      await expectBoth(page, unreadable);
      await page.keyboard.type(' and more');
      await expect(app.editorContent).toContainText(`${whole} and more`);
    });

    test('closing the note keeps what was typed', async ({ page }) => {
      const unreadable = await typeOverIt(page);
      await page.keyboard.press('Escape');
      await savedAsNew(page);
      await expectBoth(page, unreadable);
    });

    test('locking keeps what was typed, and it is told after unlocking', async ({ page }) => {
      const unreadable = await typeOverIt(page);
      await page.keyboard.press('Alt+l');
      const password = page.locator('#password');
      await expect(password).toBeVisible({ timeout: 10000 });
      await password.fill('test-password-123');
      await password.press('Enter');
      await savedAsNew(page);
      await expectBoth(page, unreadable);
    });
  });

  test.describe('with unsaved text', () => {
    async function pullWhileTyping(page: Page) {
      pull.notes = [await remoteVersion(page, local, PULLED)];

      // After the push, which would have sent what was typed before it
      pull.meanwhile = async () => {
        pull.meanwhile = undefined;
        await app.editorContent.click();
        await page.keyboard.press('ControlOrMeta+End');
        await page.keyboard.type(TYPED);
      };
      await syncNow(page);
      return local;
    }

    test('keeps what was typed', async ({ page }) => {
      const local = await pullWhileTyping(page);

      await expect(app.editorContent).toContainText(TYPED, { timeout: 5000 });
      await expect.poll(async () => (await storedNote(page, local.noteId)).text, { timeout: 5000 }).toContain(TYPED);
    });

    test('raises a conflict that still holds the pulled text', async ({ page }) => {
      await pullWhileTyping(page);

      await expect(page.getByText(/conflict/i).first()).toBeVisible({ timeout: 5000 });
      await page.getByRole('button', { name: /resolve/i }).first().click();

      const dialog = page.getByRole('dialog');
      await expect(dialog).toContainText(PULLED, { timeout: 5000 });
      await expect(dialog).toContainText(TYPED);
    });

    test('Keep Server puts the pulled text in the editor', async ({ page }) => {
      await pullWhileTyping(page);

      await page.getByRole('button', { name: /resolve/i }).first().click();
      await page.getByRole('dialog').getByRole('button', { name: /server/i }).click();

      await expect(app.editorContent).toContainText(PULLED, { timeout: 5000 });
      await expect(app.editorContent).not.toContainText(TYPED);
    });
  });
});

test.describe('A save still running when the note changes', () => {
  test('keeps the first note\'s text in the list, not the one now open', async ({ page }) => {
    const jp = new JotteryPage(page);
    await jp.setup();
    await jp.createNote('Second note');
    await jp.createNote('First note');

    await page.evaluate(async () => {
      const { noteService } = await import('/src/lib/services/noteService.ts' as string);
      const state = window as unknown as { saving?: boolean; saved?: boolean };
      const update = noteService.updateNote.bind(noteService);
      noteService.updateNote = async (...args: unknown[]) => {
        state.saving = true;
        const result = await update(...args);
        await new Promise(resolve => setTimeout(resolve, 1000));
        state.saved = true;
        return result;
      };
    });

    await jp.editorContent.click();
    await page.keyboard.insertText(' edited');
    await page.waitForFunction(() => (window as unknown as { saving?: boolean }).saving === true);

    await jp.noteListItem(/Second note/).first().click();
    await page.waitForFunction(() => (window as unknown as { saved?: boolean }).saved === true);

    const contents = await page.evaluate(async () => {
      const { notes } = await import('/src/lib/stores/appStore.ts' as string);
      let list: Array<{ content: string }> = [];
      notes.subscribe((current: Array<{ content: string }>) => { list = current; })();
      return list.map(note => note.content);
    });

    expect(contents.filter(content => content === 'Second note')).toHaveLength(1);
    expect(contents.some(content => content.includes('edited'))).toBe(true);
  });
});
