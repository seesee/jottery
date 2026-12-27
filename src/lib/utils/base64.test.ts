import { describe, it, expect } from 'vitest';
import { cryptoService } from '../services/crypto';
import { arrayBufferToBase64, pushedBlobBytes } from './base64';

describe('the size of an attachment in a push', () => {
  it.each([0, 1, 2, 3, 1000, 100_001])('pushedBlobBytes is exact for %i bytes', async size => {
    const key = await crypto.subtle.generateKey({ name: 'AES-GCM', length: 256 }, false, ['encrypt']);
    const stored = new TextEncoder().encode(JSON.stringify(await cryptoService.encryptBinary(new ArrayBuffer(size), key)));
    expect(pushedBlobBytes(size)).toBe(arrayBufferToBase64(stored).length);
  });
});
