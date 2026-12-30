import { describe, it, expect } from 'vitest';
import { cryptoService } from '../services/crypto';
import { arrayBufferToBase64, fromBase64Url, pushedBlobBytes, toBase64Url } from './base64';

describe('the size of an attachment in a push', () => {
  it.each([0, 1, 2, 3, 1000, 100_001])('pushedBlobBytes is exact for %i bytes', async size => {
    const key = await crypto.subtle.generateKey({ name: 'AES-GCM', length: 256 }, false, ['encrypt']);
    const stored = new TextEncoder().encode(JSON.stringify(await cryptoService.encryptBinary(new ArrayBuffer(size), key)));
    expect(pushedBlobBytes(size)).toBe(arrayBufferToBase64(stored).length);
  });
});

describe('base64url', () => {
  // Bytes, then their standard form's "+", "/" and "=" replaced or dropped
  it.each<[number[], string]>([
    [[], ''],
    [[0xfb], '-w'],
    [[0xfb, 0xff], '-_8'],
    [[0xfb, 0xff, 0xbf], '-_-_'],
  ])('writes %j as %j, without padding, and reads it back', (bytes, text) => {
    expect(toBase64Url(new Uint8Array(bytes))).toBe(text);
    expect(fromBase64Url(text)).toEqual(new Uint8Array(bytes));
  });

  it('writes only the bytes of a view', () => {
    expect(toBase64Url(new Uint8Array([1, 0xfb, 0xff, 2]).subarray(1, 3))).toBe('-_8');
  });

  it.each(['+w', '/w', '-w==', '-x', '-w\n', 'a', '!!'])('refuses %j', text => {
    expect(() => fromBase64Url(text)).toThrow();
  });
});
