/**
 * Base64 encoding/decoding utilities for ArrayBuffer and Uint8Array
 */

/**
 * Convert ArrayBuffer or Uint8Array to Base64 string
 */
export function arrayBufferToBase64(buffer: ArrayBuffer | Uint8Array): string {
  const bytes = buffer instanceof Uint8Array ? buffer : new Uint8Array(buffer);
  let binary = '';
  for (let i = 0; i < bytes.byteLength; i++) {
    binary += String.fromCharCode(bytes[i]);
  }
  return btoa(binary);
}

/**
 * Convert Base64 string to ArrayBuffer
 */
export function base64ToArrayBuffer(base64: string): ArrayBuffer {
  const binary = atob(base64);
  const bytes = new Uint8Array(binary.length);
  for (let i = 0; i < binary.length; i++) {
    bytes[i] = binary.charCodeAt(i);
  }
  return bytes.buffer;
}

/**
 * Convert Base64 string to Uint8Array
 */
export function base64ToUint8Array(base64: string): Uint8Array {
  const binary = atob(base64);
  const bytes = new Uint8Array(binary.length);
  for (let i = 0; i < binary.length; i++) {
    bytes[i] = binary.charCodeAt(i);
  }
  return bytes;
}

/** Base64 for URLs and ids: "-" and "_" for "+" and "/", and no padding */
export function toBase64Url(bytes: Uint8Array): string {
  return arrayBufferToBase64(bytes).replace(/\+/g, '-').replace(/\//g, '_').replace(/=+$/, '');
}

/** Read what toBase64Url writes, and nothing else: atob alone would let the standard form through */
export function fromBase64Url(text: string): Uint8Array {
  const bytes = base64ToUint8Array(text.replace(/-/g, '+').replace(/_/g, '/'));
  // atob also takes "+", "/", padding, whitespace and spare bits that are set
  if (toBase64Url(bytes) !== text) throw new Error('Not base64url');
  return bytes;
}

const GCM_TAG_BYTES = 16;
const BLOB_JSON_BYTES = 41; // {"ciphertext":"","iv":"<16 characters>"}

/** Characters that bytes take up as Base64 */
export const base64Length = (bytes: number): number => Math.ceil(bytes / 3) * 4;

/**
 * Characters an attachment takes up in a push. It is Base64 twice over: the ciphertext
 * inside the stored JSON, then that JSON for sending.
 */
export const pushedBlobBytes = (plainBytes: number): number =>
  base64Length(BLOB_JSON_BYTES + base64Length(plainBytes + GCM_TAG_BYTES));
