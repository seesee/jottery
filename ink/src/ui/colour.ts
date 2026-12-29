/** Colours as the picker shows them: hue in degrees, saturation and brightness (HSV) from 0 to 1. */
export interface Hsv {
  h: number;
  s: number;
  v: number;
}

/** Of a colour as `#rrggbb`. A grey has no hue, and gets 0. */
export function toHsv(hex: string): Hsv {
  const [r, g, b] = [1, 3, 5].map(at => parseInt(hex.slice(at, at + 2), 16) / 255);
  const most = Math.max(r, g, b);
  const range = most - Math.min(r, g, b);
  let sixth = 0;
  if (range > 0) {
    if (most === r) sixth = ((g - b) / range + 6) % 6;
    else if (most === g) sixth = (b - r) / range + 2;
    else sixth = (r - g) / range + 4;
  }
  return { h: sixth * 60, s: most === 0 ? 0 : range / most, v: most };
}

/** As `#rrggbb`, in lower case as drawings store it. */
export function toHex({ h, s, v }: Hsv): string {
  const channel = (offset: number) => {
    const sixth = (offset + h / 60) % 6;
    const value = v - v * s * Math.max(0, Math.min(sixth, 4 - sixth, 1));
    return Math.round(value * 255).toString(16).padStart(2, '0');
  };
  return `#${channel(5)}${channel(3)}${channel(1)}`;
}
