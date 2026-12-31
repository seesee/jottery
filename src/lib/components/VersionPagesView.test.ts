/**
 * The pages of an old version of a Drawing note. Storage, encryption and the drawings are
 * real. The server isn't, nor is the canvas, which happy-dom doesn't have.
 */
import { afterEach, beforeEach, describe, expect, it, vi, type Mock } from 'vitest';
import * as fs from 'fs';
import * as path from 'path';
import { mount, unmount } from 'svelte';
import { addMessages, locale } from 'svelte-i18n';
import { nodeCodec, testPng } from '../../../ink/src/testPng';
import { drawingOf, stroke, uuid } from '../../../ink/src/testSession';
import enGB from '../../locales/en-GB.json';
import { cleanupTestDB, initTestDB } from '../../test/db-utils';
import { attachmentRepository } from '../services/attachmentRepository';
import { attachmentService } from '../services/attachmentService';
import { newDrawingFile } from '../services/inkService';
import { keyManager } from '../services/keyManager';
import { repairAttachment, type RepairResult } from '../services/vaultHealthService';
import type { Attachment } from '../types';
import { pageLine } from '../utils/drawingNote';
import VersionPagesView from './VersionPagesView.svelte';

vi.mock('../utils/inkRaster', () => ({ rasteriseInBrowser: async () => testPng(nodeCodec) }));
vi.mock('../services/vaultHealthService', async original => ({
  ...await original<typeof import('../services/vaultHealthService')>(), repairAttachment: vi.fn(),
}));
vi.mock('./InkCanvasHost.svelte', async () => await import('../../test/InkCanvasHostStub.svelte'));

interface Case { name: string; text: string; before: string | null; pages: string[]; changed: number[] }
const { cases } = JSON.parse(
  fs.readFileSync(path.resolve(__dirname, '../../../docs/drawing-version-fixture.json'), 'utf-8')
) as { cases: Case[] };

const NOW = new Date(2026, 11, 29, 12);

describe('the pages of a version', () => {
  let view: ReturnType<typeof mount> | null = null;

  beforeEach(async () => {
    addMessages('en-GB', enGB);
    await locale.set('en-GB');
    const { masterKey } = await initTestDB();
    keyManager.setMasterKey({ key: masterKey, keyBytes: new Uint8Array(32), derivedAt: Date.now() });
    // Thumbnails can't be made here, so each page is shown by its own file
    vi.stubGlobal('Image', class {
      onerror?: () => void;
      set src(_: string) { queueMicrotask(() => this.onerror?.()); }
    });
    // Everything is in view
    vi.stubGlobal('IntersectionObserver', class {
      constructor(private seen: (entries: { isIntersecting: boolean }[]) => void) {}
      observe() { this.seen([{ isIntersecting: true }]); }
      disconnect() {}
    });
  });

  afterEach(async () => {
    await close();
    vi.unstubAllGlobals();
    vi.restoreAllMocks();
    keyManager.clearMasterKey();
    await cleanupTestDB();
  });

  const close = async () => {
    if (view) await unmount(view);
    view = null;
    document.body.replaceChildren();
  };
  const show = (content: string, attachments: Attachment[], before: string | null = null) => {
    view = mount(VersionPagesView, { target: document.body, props: { content, before, attachments } });
  };

  const drawn = async (n: number) =>
    attachmentService.addAttachment(await newDrawingFile(drawingOf([stroke(n, [1000, 1000, 128, 0])]), NOW));
  const listed = (id: string, more: Partial<Attachment> = {}): Attachment =>
    ({ id, data: id, filename: 'unreadable', mimeType: 'image/png', size: 1, ...more });

  /** The blob URLs that are made from now on and not yet let go */
  function watchUrls() {
    const urls = new Set<string>();
    const create = URL.createObjectURL.bind(URL);
    vi.spyOn(URL, 'createObjectURL').mockImplementation(blob => {
      const url = create(blob);
      urls.add(url);
      return url;
    });
    vi.spyOn(URL, 'revokeObjectURL').mockImplementation(url => void urls.delete(url));
    return urls;
  }

  const tiles = () => [...document.querySelectorAll<HTMLElement>('[data-testid="version-page"]')];
  const labels = () => tiles().map(tile => tile.querySelector('p')?.textContent);
  const buttons = () => [...document.querySelectorAll<HTMLButtonElement>('[data-page]')];
  const opened = () => document.querySelector<HTMLElement>('[data-testid="version-page-open"]');
  const press = (key: string) => {
    const event = new KeyboardEvent('keydown', { key, bubbles: true, cancelable: true });
    document.activeElement?.dispatchEvent(event);
  };

  it('are in the order of the text, with their labels, from the files of the version', async () => {
    const [one, two] = [await drawn(1), await drawn(2)];
    show([pageLine('Plan', two.id), 'other text', pageLine('', one.id.toUpperCase())].join('\n'), [one, two]);

    await vi.waitFor(() => expect(document.querySelectorAll('[data-page] img')).toHaveLength(2));
    expect(labels()).toEqual(['Plan', 'Page 2']);
    expect(buttons().map(button => button.getAttribute('aria-label'))).toEqual(['Page 1 of 2: Plan', 'Page 2 of 2: Page 2']);
    expect(document.body.textContent).not.toContain('other text');
    expect(repairAttachment).not.toHaveBeenCalled();
  });

  it('are marked if they changed, and counted', async () => {
    const { text, before, pages, changed } = cases.find(({ name }) => name === 'one page redrawn') as Case;
    const plain = new Uint8Array(testPng(nodeCodec));
    const files: Attachment[] = [];
    for (const id of pages) {
      const { data, ...file } = await attachmentService.addAttachment(new File([plain], 'x.png', { type: 'image/png' }));
      await attachmentRepository.storeBlob(id, await attachmentRepository.getBlob(data) as ArrayBuffer);
      files.push({ ...file, id, data: id });
    }
    show(text, files, before);

    await vi.waitFor(() => expect(buttons()).toHaveLength(pages.length));
    expect(tiles().flatMap((tile, i) => (tile.textContent?.includes('Changed in this version') ? [i] : []))).toEqual(changed);
    const described = buttons().map(button => document.getElementById(button.getAttribute('aria-describedby') ?? '')?.textContent);
    expect(described).toEqual([undefined, 'Changed in this version']);
    expect(document.querySelector('[data-testid="version-pages-summary"]')?.textContent).toBe('1 page changed, 1 removed');
  });

  it.each([
    [[1, 2], [1], '1 page changed'],
    [[1], [1, 2, 3], '2 pages removed'],
    [[2, 1], [1, 2], undefined],
  ])('say how %j differs from %j', async (now, earlier, words) => {
    const text = (ids: number[]) => ids.map(n => pageLine('x', uuid(n))).join('\n');
    show(text(now), [], text(earlier));
    expect(document.querySelector('[data-testid="version-pages-summary"]')?.textContent).toBe(words);
  });

  it('are none in a version without any, whatever else it says', () => {
    show('just text', []);
    expect(document.body.textContent).toContain('This version has no pages');
  });

  it('may have one file twice', async () => {
    const one = await drawn(1);
    show([pageLine('A', one.id), pageLine('B', one.id)].join('\n'), [one]);
    await vi.waitFor(() => expect(document.querySelectorAll('[data-page] img')).toHaveLength(2));
    expect(labels()).toEqual(['A', 'B']);
  });

  it.each([
    ['failed', 'Not on this device. Connect to the server to see it.'],
    ['not-on-server', "This drawing was never uploaded, and isn't on this device."],
  ] as const)('that are missing are being fetched, and then say why not: %s', async (result, words) => {
    const here = await drawn(1);
    const { promise, resolve } = Promise.withResolvers<RepairResult>();
    (repairAttachment as Mock).mockReturnValue(promise);
    show([pageLine('Lost', uuid(9)), pageLine('Here', here.id)].join('\n'), [listed(uuid(9)), here]);

    await vi.waitFor(() => expect(tiles()[0].textContent).toContain('Fetching…'));
    // The others don't wait for it
    await vi.waitFor(() => expect(tiles()[1].querySelector('img')).not.toBeNull());
    resolve(result);
    await vi.waitFor(() => expect(tiles()[0].textContent).toContain(words));
    expect(tiles()[0].textContent).not.toContain('Fetching…');
    expect(tiles()[0].querySelector('button')).toBeNull();
    expect(tiles()[1].querySelector('img')).not.toBeNull();
  });

  it('that are fetched are shown', async () => {
    const file = await drawn(1);
    const blob = await attachmentRepository.getBlob(file.data) as ArrayBuffer;
    await attachmentRepository.deleteAll(file.data);
    (repairAttachment as Mock).mockImplementation(async id => {
      await attachmentRepository.storeBlob(id, blob);
      return 'repaired';
    });
    show(pageLine('Back', file.id), [file]);
    await vi.waitFor(() => expect(document.querySelector('[data-page] img')).not.toBeNull());
    expect(await attachmentRepository.getBlob(file.data)).not.toBeNull();
  });

  it('say so if their file is here but cannot be read', async () => {
    await attachmentRepository.storeBlob(uuid(9), new TextEncoder().encode('{}').buffer);
    show(pageLine('Broken', uuid(9)), [listed(uuid(9))]);
    await vi.waitFor(() => expect(tiles()[0].textContent).toContain('Error loading attachment'));
  });

  it('say so, and are not fetched, if the version has no picture for them', async () => {
    show([pageLine('Unlisted', uuid(8)), pageLine('Not a picture', uuid(9))].join('\n'), [listed(uuid(9), { mimeType: 'application/pdf' })]);
    expect(tiles().map(tile => tile.textContent?.includes('Error loading attachment'))).toEqual([true, true]);
    expect(repairAttachment).not.toHaveBeenCalled();
  });

  it('open full size, read-only, and Escape goes back to the page', async () => {
    const [one, two] = [await drawn(1), await drawn(2)];
    show([pageLine('One', one.id), pageLine('Two', two.id)].join('\n'), [one, two]);
    const heard = vi.fn();
    document.body.addEventListener('keydown', heard);
    await vi.waitFor(() => expect(buttons()).toHaveLength(2));

    // Enter and Space click a button
    expect(buttons()[1]).toBeInstanceOf(HTMLButtonElement);
    buttons()[1].focus();
    buttons()[1].click();
    await vi.waitFor(() => expect(document.querySelector('[data-testid="ink-stub"]')).not.toBeNull());
    const { strokes, readOnly } = (document.querySelector('[data-testid="ink-stub"]') as HTMLElement).dataset;
    expect([strokes, readOnly]).toEqual([uuid(2), 'true']);
    expect(document.activeElement?.textContent).toContain('Back to pages');

    press('Escape');
    await vi.waitFor(() => expect(opened()).toBeNull());
    // Or it would close the history
    expect(heard).not.toHaveBeenCalled();
    await vi.waitFor(() => expect(document.activeElement).toBe(buttons()[1]));
    document.body.removeEventListener('keydown', heard);
  });

  it('that are not drawings open as pictures', async () => {
    const photo = await attachmentService.addAttachment(new File([new Uint8Array(testPng(nodeCodec))], 'photo.png', { type: 'image/png' }));
    show(pageLine('Photo', photo.id), [photo]);
    await vi.waitFor(() => expect(buttons()).toHaveLength(1));
    buttons()[0].click();
    await vi.waitFor(() => expect(opened()?.querySelector('img')?.alt).toBe('Photo'));
    expect(document.querySelector('[data-testid="ink-stub"]')).toBeNull();
    (opened()?.querySelector('button') as HTMLButtonElement).click();
    await vi.waitFor(() => expect(buttons()).toHaveLength(1));
  });

  it('leave no picture behind, and ask for nothing more, once the history closes', async () => {
    const urls = watchUrls();
    const files = [await drawn(1), await drawn(2), await drawn(3)];
    const [, lost, lostToo] = files;
    const blob = await attachmentRepository.getBlob(lost.data) as ArrayBuffer;
    for (const { data } of [lost, lostToo]) await attachmentRepository.deleteAll(data);
    const { promise, resolve } = Promise.withResolvers<RepairResult>();
    (repairAttachment as Mock).mockReturnValue(promise);
    show(files.map(({ id }) => pageLine('x', id)).join('\n'), files);
    await vi.waitFor(() => expect(document.querySelectorAll('[data-page] img')).toHaveLength(1));
    await vi.waitFor(() => expect(repairAttachment).toHaveBeenCalledWith(lost.id));
    expect(urls.size).toBe(1);

    // As when the vault locks
    keyManager.clearMasterKey();
    await close();
    await attachmentRepository.storeBlob(lost.data, blob);
    const reading = vi.spyOn(attachmentRepository, 'getBlob');
    resolve('repaired');
    await vi.waitFor(() => expect(reading).toHaveBeenCalledWith(lost.data));
    await Promise.all(reading.mock.results.map(({ value }) => value));
    for (let turn = 0; turn < 20; turn++) await Promise.resolve();
    expect(repairAttachment).toHaveBeenCalledTimes(1);
    expect(urls.size).toBe(0);
    expect(document.body.textContent).toBe('');
  });

  it('let go of the picture of an opened page when the history closes', async () => {
    const photo = await attachmentService.addAttachment(new File([new Uint8Array(testPng(nodeCodec))], 'photo.png', { type: 'image/png' }));
    const urls = watchUrls();
    show(pageLine('Photo', photo.id), [photo]);
    await vi.waitFor(() => expect(buttons()).toHaveLength(1));
    buttons()[0].click();
    await vi.waitFor(() => expect(opened()?.querySelector('img')).toBeTruthy());
    expect(urls.size).toBe(1);
    await close();
    expect(urls.size).toBe(0);
  });

  it('are told of in one place as they are fetched', async () => {
    const { promise, resolve } = Promise.withResolvers<RepairResult>();
    (repairAttachment as Mock).mockReturnValueOnce(promise).mockResolvedValue('not-on-server');
    show([7, 8, 9].map(n => pageLine('x', uuid(n))).join('\n'), [listed(uuid(8)), listed(uuid(9))]);
    const regions = document.querySelectorAll('[role="status"]');
    expect(regions).toHaveLength(1);
    await vi.waitFor(() => expect(regions[0].textContent).toContain('Fetching…'));
    resolve('failed');
    await vi.waitFor(() => expect(regions[0].textContent?.replace(/\s+/g, ' ').trim()).toBe(
      "1 picture can't be shown: Not on this device. Connect to the server to see it. "
      + "1 picture can't be shown: This drawing was never uploaded, and isn't on this device. "
      + "1 picture can't be shown: Error loading attachment"
    ));
  });

  it('let go of a picture that was still being read when the history closed', async () => {
    const photo = await attachmentService.addAttachment(new File([new Uint8Array(testPng(nodeCodec))], 'photo.png', { type: 'image/png' }));
    show(pageLine('Photo', photo.id), [photo]);
    await vi.waitFor(() => expect(document.querySelector('[data-page] img')).not.toBeNull());
    const urls = watchUrls();
    const { promise, resolve } = Promise.withResolvers<Blob>();
    const reading = vi.spyOn(attachmentService, 'getAttachmentData').mockReturnValue(promise);
    buttons()[0].click();
    await vi.waitFor(() => expect(reading).toHaveBeenCalled());
    await close();
    resolve(new Blob([new Uint8Array(testPng(nodeCodec))], { type: 'image/png' }));
    // Either it makes no URL, or it lets go of it
    for (let turn = 0; turn < 20; turn++) await Promise.resolve();
    expect(urls.size).toBe(0);
  });
});
