import { describe, expect, it } from 'vitest';
import { toHex, toHsv } from './colour';
import { INK_PALETTE } from './palette';

describe('a colour as hue, saturation and brightness', () => {
  it.each([
    ['#ff0000', { h: 0, s: 1, v: 1 }],
    ['#ffff00', { h: 60, s: 1, v: 1 }],
    ['#00ff00', { h: 120, s: 1, v: 1 }],
    ['#00ffff', { h: 180, s: 1, v: 1 }],
    ['#0000ff', { h: 240, s: 1, v: 1 }],
    ['#ff00ff', { h: 300, s: 1, v: 1 }],
    ['#ffffff', { h: 0, s: 0, v: 1 }],
    ['#000000', { h: 0, s: 0, v: 0 }],
  ])('is right for %s, both ways', (hex, hsv) => {
    expect(toHsv(hex)).toEqual(hsv);
    expect(toHex(hsv)).toBe(hex);
  });

  it.each(INK_PALETTE)('comes back the same: %s', hex => {
    expect(toHex(toHsv(hex))).toBe(hex);
  });

  it('comes back the same for every value of a channel, beside dark, middling and light ones', () => {
    const hex = (channels: number[]) => `#${channels.map(value => value.toString(16).padStart(2, '0')).join('')}`;
    const wrong: string[] = [];
    for (let value = 0; value < 256; value++) {
      for (const a of [0, 1, 127, 254, 255]) {
        for (const b of [0, 128, 255]) {
          for (const channels of [[value, a, b], [a, value, b], [a, b, value]]) {
            if (toHex(toHsv(hex(channels))) !== hex(channels)) wrong.push(hex(channels));
          }
        }
      }
    }
    expect(wrong).toEqual([]);
  });

  it('is read in either case, and written in lower case', () => {
    expect(toHex(toHsv('#ABCDEF'))).toBe('#abcdef');
  });

  it('is a colour at any hue there is, the last one too', () => {
    for (const h of [0, 59.99, 359, 359.99, 360]) expect(toHex({ h, s: 1, v: 1 })).toMatch(/^#[0-9a-f]{6}$/);
    expect(toHex({ h: 360, s: 1, v: 1 })).toBe('#ff0000');
  });
});
