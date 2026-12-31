import { describe, it, expect, beforeEach, vi, type Mock } from 'vitest';
import { get } from 'svelte/store';

vi.mock('./syncClient', async (importOriginal) => {
  const actual = await importOriginal<typeof import('./syncClient')>();
  return { ...actual, fetchAttachment: vi.fn() };
});
vi.mock('./syncRepository', () => ({
  syncRepository: { getMetadata: vi.fn(), isJoined: async () => false },
}));
vi.mock('./keyManager', () => ({
  keyManager: { getMasterKey: vi.fn() },
}));
// Decrypting a file is real, as what the server sends has to pass it
vi.mock('./crypto', async (importOriginal) => {
  const { cryptoService } = await importOriginal<typeof import('./crypto')>();
  return {
    cryptoService: {
      decryptText: vi.fn(),
      encryptBinary: cryptoService.encryptBinary.bind(cryptoService),
      decryptBinary: cryptoService.decryptBinary.bind(cryptoService),
    },
  };
});
vi.mock('./attachmentRepository', () => ({
  attachmentRepository: { storeBlob: vi.fn(), listAllIds: vi.fn() },
}));
vi.mock('./noteService', () => ({
  noteService: { permanentlyDeleteNote: vi.fn() },
}));
vi.mock('./noteRepository', () => ({
  noteRepository: { getAllNonDeleted: vi.fn() },
}));

import {
  repairAttachment,
  deleteUndecryptableNote,
  undecryptableNotes,
  recordDecryptFailure,
  resetVaultHealth,
} from './vaultHealthService';
import { fetchAttachment, SyncApiError } from './syncClient';
import { syncRepository } from './syncRepository';
import { keyManager } from './keyManager';
import { cryptoService } from './crypto';
import { attachmentRepository } from './attachmentRepository';
import { noteService } from './noteService';
import { arrayBufferToBase64 } from '../utils/base64';
import type { Note } from '../types';

const goodMetadata = {
  syncEnabled: true,
  syncEndpoint: 'https://example.org',
  apiKey: JSON.stringify({ ciphertext: 'enc', iv: 'iv' }),
};

describe('repairAttachment', () => {
  let key: CryptoKey;
  const newKey = () => crypto.subtle.generateKey({ name: 'AES-GCM', length: 256 }, true, ['encrypt', 'decrypt']);
  const base64 = (text: string) => arrayBufferToBase64(new TextEncoder().encode(text).buffer as ArrayBuffer);
  /** A file as it is stored, here and on the server */
  const encryptedWith = async (fileKey: CryptoKey) =>
    JSON.stringify(await cryptoService.encryptBinary(new TextEncoder().encode('hello').buffer as ArrayBuffer, fileKey));

  beforeEach(async () => {
    key = await newKey();
    vi.clearAllMocks();
    (syncRepository.getMetadata as Mock).mockResolvedValue(goodMetadata);
    (keyManager.getMasterKey as Mock).mockReturnValue({ key });
    (cryptoService.decryptText as Mock).mockResolvedValue('plain-api-key');
  });

  it('fetches the blob, stores it locally, and reports repaired', async () => {
    const file = await encryptedWith(key);
    (fetchAttachment as Mock).mockResolvedValue({ id: 'att1', data: base64(file) });

    const result = await repairAttachment('att1');

    expect(result).toBe('repaired');
    expect(fetchAttachment).toHaveBeenCalledWith('https://example.org', 'plain-api-key', 'att1');
    const [storedId, storedBuffer] = (attachmentRepository.storeBlob as Mock).mock.calls[0];
    expect(storedId).toBe('att1');
    expect(new TextDecoder().decode(storedBuffer)).toBe(file);
  });

  it.each([
    ['not a file at all', async () => 'hello'],
    ['JSON that is not a file', async () => 'null'],
    ["another vault's file", async () => encryptedWith(await newKey())],
    ['a file cut short', async () => {
      const file = JSON.parse(await encryptedWith(key));
      return JSON.stringify({ ...file, ciphertext: file.ciphertext.slice(0, 8) });
    }],
  ])('stores nothing when the server sends %s, so what is here stays', async (_, sent) => {
    (fetchAttachment as Mock).mockResolvedValue({ id: 'att1', data: base64(await sent()) });

    expect(await repairAttachment('att1')).toBe('failed');
    expect(attachmentRepository.storeBlob).not.toHaveBeenCalled();
  });

  it('stores nothing when the server answers with another attachment', async () => {
    (fetchAttachment as Mock).mockResolvedValue({ id: 'att2', data: base64(await encryptedWith(key)) });

    expect(await repairAttachment('att1')).toBe('failed');
    expect(attachmentRepository.storeBlob).not.toHaveBeenCalled();
  });

  it('reports not-on-server when the server returns 404', async () => {
    (fetchAttachment as Mock).mockRejectedValue(new SyncApiError('Attachment fetch failed', 404, 'Attachment not found'));
    expect(await repairAttachment('att1')).toBe('not-on-server');
    expect(attachmentRepository.storeBlob).not.toHaveBeenCalled();
  });

  it('reports failed on other fetch errors', async () => {
    (fetchAttachment as Mock).mockRejectedValue(new Error('network down'));
    expect(await repairAttachment('att1')).toBe('failed');
    expect(attachmentRepository.storeBlob).not.toHaveBeenCalled();
  });

  it('reports failed when sync is not configured', async () => {
    (syncRepository.getMetadata as Mock).mockResolvedValue(null);
    expect(await repairAttachment('att1')).toBe('failed');
    expect(fetchAttachment).not.toHaveBeenCalled();
  });

  it('reports failed when the app is locked', async () => {
    (keyManager.getMasterKey as Mock).mockReturnValue(null);
    expect(await repairAttachment('att1')).toBe('failed');
    expect(fetchAttachment).not.toHaveBeenCalled();
  });
});

describe('deleteUndecryptableNote', () => {
  const note = {
    id: 'bad-note',
    createdAt: 'c',
    modifiedAt: 'm',
    content: 'x',
  } as unknown as Note;

  beforeEach(() => {
    vi.clearAllMocks();
    resetVaultHealth();
    recordDecryptFailure(note, new Error('nope'));
  });

  it('permanently deletes and prunes the store entry', async () => {
    (noteService.permanentlyDeleteNote as Mock).mockResolvedValue(undefined);
    await deleteUndecryptableNote('bad-note');
    expect(noteService.permanentlyDeleteNote).toHaveBeenCalledWith('bad-note');
    expect(get(undecryptableNotes)).toHaveLength(0);
  });

  it('keeps the entry when deletion fails', async () => {
    (noteService.permanentlyDeleteNote as Mock).mockRejectedValue(new Error('boom'));
    await expect(deleteUndecryptableNote('bad-note')).rejects.toThrow('boom');
    expect(get(undecryptableNotes)).toHaveLength(1);
  });
});
