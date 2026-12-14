import { describe, it, expect } from 'vitest';
import { formatBytes } from './format';

describe('formatBytes', () => {
  it('writes nothing as 0 B', () => {
    expect(formatBytes(0)).toBe('0 B');
  });

  it('picks the unit that fits', () => {
    expect(formatBytes(512)).toBe('512 B');
    expect(formatBytes(1024)).toBe('1 KB');
    expect(formatBytes(1536)).toBe('1.5 KB');
    expect(formatBytes(5 * 1024 * 1024)).toBe('5 MB');
    expect(formatBytes(2.25 * 1024 ** 3)).toBe('2.25 GB');
  });

  it('has a unit for a terabyte and more', () => {
    expect(formatBytes(1024 ** 4)).toBe('1 TB');
    expect(formatBytes(3 * 1024 ** 5)).toBe('3 PB');
  });

  it('stays in the largest unit beyond it, rather than running out of names', () => {
    expect(formatBytes(1024 ** 6)).toBe('1024 PB');
  });

  it('never names a unit that does not exist for a fraction or a bad number', () => {
    expect(formatBytes(0.5)).toBe('0.5 B');
    expect(formatBytes(-1)).toBe('0 B');
    expect(formatBytes(Number.NaN)).toBe('0 B');
  });
});
