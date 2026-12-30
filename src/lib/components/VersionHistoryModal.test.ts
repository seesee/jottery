/**
 * Looking at old versions of a note. The versions, their files and the preview are real.
 * The server isn't, nor is the canvas, which happy-dom doesn't have.
 */
import { afterEach, beforeEach, describe, expect, it, vi, type Mock } from 'vitest';
import { mount, unmount } from 'svelte';
import { addMessages, locale } from 'svelte-i18n';
import { nodeCodec, testPng } from '../../../ink/src/testPng';
import { drawingOf, stroke, uuid } from '../../../ink/src/testSession';
import enGB from '../../locales/en-GB.json';
import { cleanupTestDB, createTestNote, initTestDB } from '../../test/db-utils';
import { reactiveProps } from '../../test/reactiveProps.svelte';
import { attachmentRepository } from '../services/attachmentRepository';
import { attachmentService } from '../services/attachmentService';
import { cryptoService } from '../services/crypto';
import { getDB, STORES } from '../services/db';
import { newDrawingFile } from '../services/inkService';
import { keyManager } from '../services/keyManager';
import { noteRepository } from '../services/noteRepository';
import { noteService } from '../services/noteService';
import { repairAttachment, type RepairResult } from '../services/vaultHealthService';
import { versionRepository } from '../services/versionRepository';
import type { Attachment, NoteVersion } from '../types';
import { pageLine } from '../utils/drawingNote';
import VersionHistoryModal from './VersionHistoryModal.svelte';

vi.mock('../utils/inkRaster', () => ({ rasteriseInBrowser: async () => testPng(nodeCodec) }));
vi.mock('../services/vaultHealthService', async original => ({
  ...await original<typeof import('../services/vaultHealthService')>(), repairAttachment: vi.fn(),
}));
vi.mock('./InkCanvasHost.svelte', async () => await import('../../test/InkCanvasHostStub.svelte'));

const NOTE = uuid(1000);
const NOW = new Date(2026, 11, 29, 12);

describe('the version history', () => {
  let view: ReturnType<typeof mount> | null = null;
  /** What the open modal was given, to change as the app does */
  let given: { show: boolean; noteId: string };
  let key: CryptoKey;

  beforeEach(async () => {
    addMessages('en-GB', enGB);
    await locale.set('en-GB');
    const { masterKey } = await initTestDB();
    key = masterKey;
    keyManager.setMasterKey({ key, keyBytes: new Uint8Array(32), derivedAt: Date.now() });
    vi.stubGlobal('Image', class {
      onerror?: () => void;
      set src(_: string) { queueMicrotask(() => this.onerror?.()); }
    });
    vi.stubGlobal('IntersectionObserver', class {
      constructor(private seen: (entries: { isIntersecting: boolean }[]) => void) {}
      observe() { this.seen([{ isIntersecting: true }]); }
      disconnect() {}
    });
  });

  afterEach(async () => {
    if (view) await unmount(view);
    view = null;
    document.body.replaceChildren();
    vi.unstubAllGlobals();
    vi.restoreAllMocks();
    keyManager.clearMasterKey();
    await cleanupTestDB();
  });

  const encrypted = async (text: string) => JSON.stringify(await cryptoService.encryptText(text, key));

  /** Store a version. The number says where it is in the list, the highest first. */
  async function keep(version: number, content: string, more: Partial<Record<keyof NoteVersion, unknown>> = {}) {
    await getDB().put(STORES.NOTE_VERSIONS, {
      versionKey: `${NOTE}:${version}`, noteId: NOTE, version, createdAt: NOW.toISOString(), syncedAt: NOW.toISOString(),
      content: await encrypted(content), tags: [], attachments: [], reason: 'manual-sync', ...more,
    } as NoteVersion);
  }
  const drawing = { syntaxLanguage: 'drawing' };
  const markdown = { syntaxLanguage: 'markdown' };

  const drawn = async (n: number) =>
    attachmentService.addAttachment(await newDrawingFile(drawingOf([stroke(n, [1000, 1000, 128, 0])]), NOW));
  const photo = (name: string, type = 'image/png') =>
    attachmentService.addAttachment(new File([new Uint8Array(testPng(nodeCodec))], name, { type }));
  /** Take the file off this device, and give what would put it back */
  async function lose(attachment: Attachment) {
    const blob = await attachmentRepository.getBlob(attachment.data) as ArrayBuffer;
    await attachmentRepository.deleteAll(attachment.data);
    return () => attachmentRepository.storeBlob(attachment.data, blob);
  }

  async function open(props: Record<string, unknown> = {}) {
    const onClose = vi.fn();
    const reactive = reactiveProps({ show: true, noteId: NOTE, onClose, ...props });
    given = reactive;
    view = mount(VersionHistoryModal, { target: document.body, props: reactive });
    await vi.waitFor(() => expect(entries().length).toBeGreaterThan(0));
    return onClose;
  }

  const all = <T extends HTMLElement>(selector: string) => [...document.querySelectorAll<T>(selector)];
  const button = (name: string) => all<HTMLButtonElement>('button').find(({ textContent }) => textContent?.trim() === name);
  const entries = () => all<HTMLButtonElement>('button').filter(({ textContent }) => /^\s*v\d+/.test(textContent ?? ''));
  const text = () => document.querySelector('pre.font-mono')?.textContent;
  const preview = () => document.querySelector<HTMLElement>('[data-testid="version-markdown"]');
  const dialog = () => document.querySelector<HTMLElement>('[role="dialog"]');
  const escape = () => dialog()?.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true, cancelable: true }));
  const pages = () => all('[data-testid="version-page"]');
  const pictures = () => [...preview()?.querySelectorAll('img') ?? []].map(img => img.getAttribute('src')?.split(':')[0]);

  it('shows a version of a drawing as its pages, from its own files', async () => {
    // The note has neither the page nor the file any more
    await getDB().put(STORES.NOTES, createTestNote({ id: NOTE, content: await encrypted(''), syntaxLanguage: 'drawing' }));
    const [old, one, two] = [await drawn(1), await drawn(2), await drawn(3)];
    await keep(2, [pageLine('Plan', one.id), pageLine('More', two.id)].join('\n'), { ...drawing, attachments: [one, two] });
    await keep(1, pageLine('Plan', old.id), { ...drawing, attachments: [old] });
    await open();

    expect(button('Preview')?.getAttribute('aria-pressed')).toBe('true');
    expect(text()).toBeUndefined();
    await vi.waitFor(() => expect(all('[data-page] img')).toHaveLength(2));
    // Beside the entry below it
    expect(document.body.textContent).toContain('2 pages changed, 1 removed');

    entries()[1].click();
    await vi.waitFor(() => expect(pages()).toHaveLength(1));
    await vi.waitFor(() => expect(all('[data-page] img')).toHaveLength(1));
    expect(document.body.textContent).not.toContain('Changed in this version');
    all('[data-page]')[0].click();
    await vi.waitFor(() => expect(document.querySelector<HTMLElement>('[data-testid="ink-stub"]')?.dataset.strokes).toBe(uuid(1)));
  });

  it('shows the text of a drawing on request, whole, and goes on so with the next version', async () => {
    const content = `intro\n${pageLine('Plan', uuid(9))}`;
    await keep(2, content, drawing);
    await keep(1, 'older', drawing);
    await open();
    button('Text')?.click();
    await vi.waitFor(() => expect(text()).toBe(content));
    expect(button('Text')?.getAttribute('aria-pressed')).toBe('true');
    expect(button('Preview')?.getAttribute('aria-pressed')).toBe('false');
    expect(pages()).toHaveLength(0);

    entries()[1].click();
    await vi.waitFor(() => expect(text()).toBe('older'));
    button('Preview')?.click();
    await vi.waitFor(() => expect(document.body.textContent).toContain('This version has no pages'));
  });

  it('shows a version of a Markdown note as its preview, with nothing to edit or follow', async () => {
    const [ink, named] = [await drawn(1), await photo('photo.png')];
    await keep(1, [
      '# Title', `![d](attachment:${ink.id.toUpperCase()})`, '![p](attachment:photo.png)',
      '[site](https://example.org) [[Nowhere]]', '- [ ] task',
    ].join('\n\n'), { ...markdown, attachments: [ink, named] });
    await open();

    await vi.waitFor(() => expect(pictures()).toEqual(['blob', 'blob']));
    expect(preview()?.querySelector('h1')?.textContent).toBe('Title');
    expect(preview()?.querySelectorAll('button, a[href], [data-preview-container]')).toHaveLength(0);
    expect(preview()?.textContent).toContain('site');
    expect(preview()?.querySelector('input')?.disabled).toBe(true);
    expect(document.querySelector('[data-preview-container]')).toBeNull();
    expect(repairAttachment).not.toHaveBeenCalled();

    button('Text')?.click();
    await vi.waitFor(() => expect(text()).toContain('# Title'));
  });

  it('finds a picture by its id however each reference to it is written', async () => {
    const file = await photo('one.png');
    const ids = [file.id, file.id.toUpperCase(), file.id.replaceAll('-', '').toUpperCase()];
    await keep(1, ids.map(id => `![x](attachment:${id})`).join('\n\n'), { ...markdown, attachments: [file] });
    await open();
    await vi.waitFor(() => expect(pictures()).toEqual(['blob', 'blob', 'blob']));
    expect(preview()?.innerHTML).not.toContain('not found');
  });

  it('says so if the Markdown is too deep to be drawn, as the preview of the note does', async () => {
    await keep(1, '>'.repeat(3000), markdown);
    await open();
    await vi.waitFor(() => expect(preview()?.textContent).toContain('Error rendering markdown'));
  });

  it('goes back from an opened page with Escape, wherever the focus is', async () => {
    const file = await photo('one.png');
    await keep(1, pageLine('Photo', file.id), { ...drawing, attachments: [file] });
    const onClose = await open();
    await vi.waitFor(() => expect(all('[data-page]')).toHaveLength(1));
    all('[data-page]')[0].click();
    const opened = () => document.querySelector('[data-testid="version-page-open"]');
    await vi.waitFor(() => expect(opened()?.querySelector('img')).toBeTruthy());

    // Where a click on the picture puts it
    dialog()?.focus();
    escape();
    await vi.waitFor(() => expect(opened()).toBeNull());
    expect(onClose).not.toHaveBeenCalled();
    escape();
    expect(onClose).toHaveBeenCalled();
  });

  it('closes with Escape for a note without versions, after another was closed with a page open', async () => {
    const file = await photo('one.png');
    await keep(1, pageLine('Photo', file.id), { ...drawing, attachments: [file] });
    const onClose = await open();
    await vi.waitFor(() => expect(all('[data-page]')).toHaveLength(1));
    all('[data-page]')[0].click();
    await vi.waitFor(() => expect(document.querySelector('[data-testid="version-page-open"]')).toBeTruthy());

    given.show = false;
    await vi.waitFor(() => expect(dialog()).toBeNull());
    given.noteId = uuid(1001);
    given.show = true;
    await vi.waitFor(() => expect(document.body.textContent).toContain(enGB.versionHistory.versionsCreatedDuringSync));
    escape();
    expect(onClose).toHaveBeenCalled();
  });

  it('fetches only the pictures that a preview shows, and draws it again when one arrives', async () => {
    const files = {
      byId: await photo('one.png'), byName: await photo('two.png'), pdf: await photo('doc.pdf', 'application/pdf'),
      linked: await photo('linked.png'), unused: await photo('unused.png'),
    };
    const putBack = new Map<string, () => Promise<void>>();
    for (const file of Object.values(files)) putBack.set(file.id, await lose(file));
    const answers = new Map<string, (result: RepairResult) => void>();
    (repairAttachment as Mock).mockImplementation(id => new Promise(resolve => answers.set(id, resolve)));

    await keep(1, [
      `![a](attachment:${files.byId.id})`, '![b](attachment:two.png)', `![c](attachment:${files.pdf.id})`,
      `[d](attachment:${files.linked.id})`,
    ].join('\n\n'), { ...markdown, attachments: Object.values(files) });
    await open();

    await vi.waitFor(() => expect([...answers.keys()]).toEqual([files.byId.id]));
    await putBack.get(files.byId.id)?.();
    answers.get(files.byId.id)?.('repaired');
    await vi.waitFor(() => expect(pictures()).toEqual(['blob', 'data']));
    await vi.waitFor(() => expect([...answers.keys()]).toEqual([files.byId.id, files.byName.id]));
    answers.get(files.byName.id)?.('failed');
    await vi.waitFor(() => expect(document.body.textContent).toContain("1 picture can't be shown: Not on this device. Connect to the server to see it."));
    expect(answers.size).toBe(2);
  });

  it('says why each picture of a preview could not be had', async () => {
    const files = [await photo('one.png'), await photo('two.png'), await photo('three.png')];
    for (const file of files) await lose(file);
    (repairAttachment as Mock).mockImplementation(async id => (id === files[0].id ? 'failed' : 'not-on-server'));
    await keep(1, files.map(({ id }) => `![x](attachment:${id})`).join('\n\n'), { ...markdown, attachments: files });
    await open();
    const status = document.querySelector('[role="status"]');
    expect(status).not.toBeNull();
    await vi.waitFor(() => {
      expect(status?.textContent).toContain("can't be shown");
      const line = document.querySelector('[data-testid="version-pictures-missing"]')?.textContent?.replace(/\s+/g, ' ').trim();
      expect(line).toBe("1 picture can't be shown: Not on this device. Connect to the server to see it. "
        + "2 pictures can't be shown: This drawing was never uploaded, and isn't on this device.");
    });
  });

  it('goes on with another version as if nothing had been asked for the last, and asks for a file once', async () => {
    const [lost, lostToo, own] = [await drawn(1), await drawn(2), await drawn(3)];
    const putBack = await lose(lost);
    await lose(lostToo);
    const answers: ((result: RepairResult) => void)[] = [];
    (repairAttachment as Mock).mockImplementation(() => new Promise(resolve => answers.push(resolve)));
    const asked = () => (repairAttachment as Mock).mock.calls.map(([id]) => id);
    await keep(2, [pageLine('Lost', lost.id), pageLine('Lost too', lostToo.id)].join('\n'), { ...drawing, attachments: [lost, lostToo] });
    await keep(1, pageLine('Own', own.id), { ...drawing, attachments: [own] });
    await open();
    await vi.waitFor(() => expect(asked()).toEqual([lost.id]));

    entries()[1].click();
    await vi.waitFor(() => expect(all('[data-page] img')).toHaveLength(1));
    const shown = all('[data-page] img')[0];
    const src = shown.getAttribute('src');
    await putBack();
    const reading = vi.spyOn(attachmentRepository, 'getBlob');
    answers[0]('repaired');
    // The answer is looked at once more in the storage. After that, nothing waits.
    await vi.waitFor(() => expect(reading).toHaveBeenCalledWith(lost.data));
    await Promise.all(reading.mock.results.map(({ value }) => value));
    for (let turn = 0; turn < 20; turn++) await Promise.resolve();
    expect(pages().map(page => page.querySelector('p')?.textContent)).toEqual(['Own']);
    expect(all('[data-page] img')).toEqual([shown]);
    expect(shown.getAttribute('src')).toBe(src);
    // Nor is the rest of the last version asked for
    expect(asked()).toEqual([lost.id]);

    entries()[0].click();
    await vi.waitFor(() => expect(all('[data-page] img')).toHaveLength(1));
    await vi.waitFor(() => expect(asked()).toEqual([lost.id, lostToo.id]));
  });

  it('has only the text of a version of another type', async () => {
    await keep(2, 'let a;', { syntaxLanguage: 'javascript' });
    await keep(1, 'old');
    await open();
    for (const [index, content] of ['let a;', 'old'].entries()) {
      entries()[index].click();
      await vi.waitFor(() => expect(text()).toBe(content));
      expect([button('Preview'), button('Text')]).toEqual([undefined, undefined]);
    }
  });

  it.each([
    ['sync', 'Synced'],
    ['manual-sync', 'Saved'],
    ['pre-replace', 'Before a drawing changed'],
    ['pre-overwrite', 'Before being overwritten'],
    ['pre-restore', 'Before a restore'],
    ['sync-conflict-resolved', 'After a conflict was resolved'],
    ['conflict', 'After a conflict was resolved'],
    ['backup-restore', 'Saved'],
    ['constructor', 'Saved'],
  ])('says of a version kept for %s: %s', async (reason, label) => {
    await keep(1, 'x', { reason });
    await open();
    expect(entries()[0].textContent).toContain(label);
  });

  it('writes nothing for looking', async () => {
    const [one, lost, named] = [await drawn(1), await drawn(2), await photo('photo.png')];
    const putBack = await lose(lost);
    (repairAttachment as Mock).mockImplementation(async () => {
      await putBack();
      return 'repaired';
    });
    await getDB().put(STORES.NOTES, createTestNote({ id: NOTE, content: await encrypted('now'), attachments: [named] }));
    await keep(3, pageLine('Lost', lost.id), { ...drawing, attachments: [lost] });
    await keep(2, pageLine('One', one.id), { ...drawing, attachments: [one] });
    await keep(1, '![p](attachment:photo.png)', { ...markdown, attachments: [named] });
    const stored = async () => JSON.stringify([await getDB().getAll(STORES.NOTES), await getDB().getAll(STORES.NOTE_VERSIONS)]);
    const before = await stored();
    const writes = [
      vi.spyOn(noteRepository, 'update'), vi.spyOn(noteService, 'updateNote'),
      vi.spyOn(versionRepository, 'createVersion'), vi.spyOn(versionRepository, 'snapshot'),
    ];

    await open();
    await vi.waitFor(() => expect(all('[data-page] img')).toHaveLength(1));
    all('[data-page]')[0].click();
    await vi.waitFor(() => expect(document.querySelector('[data-testid="ink-stub"]')).not.toBeNull());
    entries()[1].click();
    await vi.waitFor(() => expect(all('[data-page] img')).toHaveLength(1));
    entries()[2].click();
    await vi.waitFor(() => expect(pictures()).toEqual(['blob']));
    button('Text')?.click();
    await vi.waitFor(() => expect(text()).toContain('photo.png'));

    for (const write of writes) expect(write).not.toHaveBeenCalled();
    expect(await stored()).toBe(before);
  });

  it('opens with a version that cannot be read, and shows the rest', async () => {
    await keep(2, 'x', { ...drawing, content: 'garbage' });
    await keep(1, 'readable', drawing);
    await open();
    expect(entries()).toHaveLength(1);
    button('Text')?.click();
    await vi.waitFor(() => expect(text()).toBe('readable'));
  });

  it.each(['Preview', 'Text'])('restores from %s', async form => {
    vi.spyOn(noteService, 'restoreNoteVersion').mockResolvedValue(createTestNote());
    await keep(2, 'x', drawing);
    await keep(1, 'y', drawing);
    const onClose = await open({ currentVersion: 2 });
    entries()[1].click();
    await vi.waitFor(() => expect(button(form)).toBeDefined());
    button(form)?.click();
    await vi.waitFor(() => expect(button('Restore this version')).toBeDefined());
    button('Restore this version')?.click();
    await vi.waitFor(() => expect(button('Restore')).toBeDefined());
    button('Restore')?.click();
    await vi.waitFor(() => expect(onClose).toHaveBeenCalled());
    expect(noteService.restoreNoteVersion).toHaveBeenCalledWith(NOTE, `${NOTE}:1`);
  });

  describe('with two versions of one number, as two devices can make', () => {
    const labels = () => entries().map(entry => entry.textContent!.includes('(current)'));
    beforeEach(async () => {
      await keep(2, 'mine', { ...drawing, contentHash: 'my token' });
      await keep(2, 'theirs', { ...drawing, versionKey: uuid(2), contentHash: 'their token', createdAt: new Date(2026, 11, 28).toISOString() });
    });

    it('calls only the one the note holds current, and restores the other', async () => {
      await getDB().put(STORES.NOTES, createTestNote({ id: NOTE, version: 2, contentHash: 'my token' }));
      vi.spyOn(noteService, 'restoreNoteVersion').mockResolvedValue(createTestNote());
      const onClose = await open({ currentVersion: 2 });
      expect(labels()).toEqual([true, false]);
      expect(button('Restore this version')).toBeUndefined();

      entries()[1].click();
      await vi.waitFor(() => expect(button('Restore this version')).toBeDefined());
      button('Restore this version')?.click();
      await vi.waitFor(() => expect(button('Restore')).toBeDefined());
      button('Restore')?.click();
      await vi.waitFor(() => expect(onClose).toHaveBeenCalled());
      expect(noteService.restoreNoteVersion).toHaveBeenCalledWith(NOTE, uuid(2));
    });

    it('calls neither current if the note has changed since', async () => {
      await getDB().put(STORES.NOTES, createTestNote({ id: NOTE, version: 2, contentHash: 'a later token' }));
      await open({ currentVersion: 2 });
      expect(labels()).toEqual([false, false]);
      expect(button('Restore this version')).toBeDefined();
    });
  });

  it.each([
    ['another device\'s', 'their token', false],
    ['the note\'s own', 'my token', true],
  ])('with one version of the note\'s number, %s, knows by its token whether it is current', async (_whose, contentHash, isCurrent) => {
    await getDB().put(STORES.NOTES, createTestNote({ id: NOTE, version: 2, contentHash: 'my token' }));
    await keep(2, 'text', { ...drawing, versionKey: uuid(2), contentHash });
    await open({ currentVersion: 2 });
    expect(entries()[0].textContent!.includes('(current)')).toBe(isCurrent);
    expect(button('Restore this version') === undefined).toBe(isCurrent);
  });

  it('leaves no picture of a preview behind when it goes', async () => {
    const named = await photo('photo.png');
    await keep(1, '![p](attachment:photo.png)', { ...markdown, attachments: [named] });
    const urls = new Set<string>();
    const create = URL.createObjectURL.bind(URL);
    vi.spyOn(URL, 'createObjectURL').mockImplementation(blob => {
      const url = create(blob);
      urls.add(url);
      return url;
    });
    vi.spyOn(URL, 'revokeObjectURL').mockImplementation(url => void urls.delete(url));
    await open();
    await vi.waitFor(() => expect(pictures()).toEqual(['blob']));
    expect(urls.size).toBe(1);
    if (view) await unmount(view);
    view = null;
    expect(urls.size).toBe(0);
  });
});
