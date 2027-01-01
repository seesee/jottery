/**
 * The passwords, keys and servers of the tests, all made up. They have one place, so that whoever
 * scans the source for secrets, or adds a test, needn't wonder about any other.
 */

/** Of the notes, which wraps the keys */
export const PASSWORD = 'notes-password-correct-horse';
export const OTHER_PASSWORD = 'another-password-battery';
export const THIRD_PASSWORD = 'a-third-password-staple';

/** A vault's own master key */
export const LOCAL_KEY = new Uint8Array(32).fill(7);

export const SYNC_KEY = Uint8Array.from({ length: 32 }, (_, index) => index * 7 + 1);
export const OTHER_SYNC_KEY = Uint8Array.from({ length: 32 }, (_, index) => 255 - index);
/** As they are derived from those two */
export const KEY_ID = 'NiZAdFRLBbbwGUREteUuSA';
export const OTHER_KEY_ID = '-wMi8KzpkKV_ZLVMh2Bvyw';

/** A device's key for its server */
export const API_KEY = 'made-up-api-key';

export const SERVER = 'https://sync.example.com';
export const OTHER_SERVER = 'https://other.example.com';
