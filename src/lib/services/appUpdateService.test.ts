import { describe, it, expect } from 'vitest';
import { versionUrl } from './appUpdateService';

describe('versionUrl', () => {
  it('is at the site root when the app is', () => {
    expect(versionUrl('https://notes.example/', 5)).toBe('https://notes.example/version.json?t=5');
    expect(versionUrl('https://notes.example/work', 5)).toBe('https://notes.example/version.json?t=5');
  });

  it('follows the app to a subpath, where /version.json would be someone else\'s', () => {
    expect(versionUrl('https://example.org/jottery/', 5)).toBe('https://example.org/jottery/version.json?t=5');
    expect(versionUrl('https://example.org/jottery/work', 5)).toBe('https://example.org/jottery/version.json?t=5');
  });
});
