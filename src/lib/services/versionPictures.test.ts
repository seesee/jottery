/** Which of a version's pictures are here, and what becomes of asking the server for the rest */
import { beforeEach, describe, expect, it, vi, type Mock } from 'vitest';

vi.mock('./attachmentRepository', () => ({ attachmentRepository: { getBlob: vi.fn() } }));
vi.mock('./vaultHealthService', () => ({ repairAttachment: vi.fn() }));

import { attachmentRepository } from './attachmentRepository';
import { repairAttachment, type RepairResult } from './vaultHealthService';
import { fetchPictures, type PictureState } from './versionPictures';
import type { Attachment } from '../types';

const attachment = (id: string, data = id): Attachment => ({ id, data, filename: '', mimeType: 'image/png', size: 1 });

describe('fetchPictures', () => {
  /** The files on this device */
  let stored: Set<string>;
  let told: [string, PictureState][];
  const onChange = (id: string, state: PictureState) => void told.push([id, state]);
  /** Answers for what was asked of the server, in order */
  let answers: ((result: RepairResult) => void)[];
  const asked = () => (repairAttachment as Mock).mock.calls.map(([id]) => id);

  beforeEach(() => {
    stored = new Set();
    told = [];
    answers = [];
    (attachmentRepository.getBlob as Mock).mockImplementation(async id => (stored.has(id) ? new ArrayBuffer(1) : null));
    (repairAttachment as Mock).mockImplementation(id => new Promise<RepairResult>(resolve => {
      answers.push(result => {
        if (result === 'repaired') stored.add(id);
        resolve(result);
      });
    }));
  });

  it('does not ask for a file that is here', async () => {
    stored.add('a');
    fetchPictures([attachment('a')], new Set(), onChange);
    await vi.waitFor(() => expect(told).toEqual([['a', 'here']]));
    expect(repairAttachment).not.toHaveBeenCalled();
  });

  it.each([
    ['repaired', 'here'],
    ['not-on-server', 'not-on-server'],
    ['failed', 'unreachable'],
  ] as const)('tells that a missing file is being fetched, then of %s as %s', async (result, state) => {
    fetchPictures([attachment('a')], new Set(), onChange);
    await vi.waitFor(() => expect(answers).toHaveLength(1));
    expect(told).toEqual([['a', 'fetching']]);
    answers[0](result);
    await vi.waitFor(() => expect(told).toEqual([['a', 'fetching'], ['a', state]]));
  });

  it('asks for one at a time, and goes on after a failure', async () => {
    stored.add('b');
    fetchPictures([attachment('a'), attachment('b'), attachment('c')], new Set(), onChange);
    await vi.waitFor(() => expect(answers).toHaveLength(1));
    // What is here doesn't wait for what isn't
    expect(told).toEqual([['a', 'fetching'], ['b', 'here'], ['c', 'fetching']]);
    expect(asked()).toEqual(['a']);
    answers[0]('failed');
    await vi.waitFor(() => expect(answers).toHaveLength(2));
    answers[1]('repaired');
    await vi.waitFor(() => expect(told.slice(3)).toEqual([['a', 'unreachable'], ['c', 'here']]));
  });

  it('tells nothing once stopped, and asks for nothing more', async () => {
    const session = new Set<string>();
    const stop = fetchPictures([attachment('a'), attachment('b')], session, onChange);
    await vi.waitFor(() => expect(answers).toHaveLength(1));
    stop();
    told = [];
    answers[0]('repaired');

    // Once this has settled, so has the one that was stopped
    fetchPictures([attachment('a')], session, onChange);
    await vi.waitFor(() => expect(told.at(-1)).toEqual(['a', 'here']));
    expect(told.every(([id]) => id === 'a')).toBe(true);
    expect(asked()).toEqual(['a']);
  });

  it('asks for an id once in a session, whatever its case, and tells the answer again', async () => {
    const session = new Set<string>();
    fetchPictures([attachment('a'), attachment('A')], session, onChange);
    await vi.waitFor(() => expect(answers).toHaveLength(1));
    answers[0]('not-on-server');
    await vi.waitFor(() => expect(told.filter(([, state]) => state === 'not-on-server')).toHaveLength(2));

    told = [];
    fetchPictures([attachment('a')], session, onChange);
    await vi.waitFor(() => expect(told.at(-1)).toEqual(['a', 'not-on-server']));
    expect(asked()).toEqual(['a']);
  });

  it('waits for the answer to what an earlier version asked', async () => {
    const session = new Set<string>();
    fetchPictures([attachment('a')], session, () => {})();
    fetchPictures([attachment('a')], session, onChange)();
    const stop = fetchPictures([attachment('a')], session, onChange);
    await vi.waitFor(() => expect(answers).toHaveLength(1));
    stop();
    fetchPictures([attachment('a')], session, onChange);
    await vi.waitFor(() => expect(told.at(-1)).toEqual(['a', 'fetching']));
    answers[0]('repaired');
    await vi.waitFor(() => expect(told.at(-1)).toEqual(['a', 'here']));
    expect(asked()).toEqual(['a']);
  });

  it('asks again in another session', async () => {
    for (const count of [1, 2]) {
      fetchPictures([attachment('a')], new Set(), onChange);
      await vi.waitFor(() => expect(answers).toHaveLength(count));
      answers[count - 1]('failed');
      await vi.waitFor(() => expect(told.at(-1)).toEqual(['a', 'unreachable']));
    }
    expect(asked()).toEqual(['a', 'a']);
  });

  it('says that a file cannot be had if the storage cannot be read', async () => {
    (attachmentRepository.getBlob as Mock).mockRejectedValue(new Error('closed'));
    fetchPictures([attachment('a')], new Set(), onChange);
    await vi.waitFor(() => expect(told.at(-1)).toEqual(['a', 'unreachable']));
    expect(repairAttachment).not.toHaveBeenCalled();
  });

  it('looks for the file under the name it is stored by, as a restore does', async () => {
    stored.add('blob');
    fetchPictures([attachment('a', 'blob')], new Set(), onChange);
    await vi.waitFor(() => expect(told).toEqual([['a', 'here']]));
  });
});
