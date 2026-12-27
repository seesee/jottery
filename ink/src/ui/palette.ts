/** The inks and the sizes the toolbar offers. Widths are in tenths of a unit, opacities in per cent. */
import type { Tool } from '../format';
import type { ToolStyle } from '../input';

export const INK_PALETTE = ['#1a1a1a', '#5b6570', '#c62828', '#ef6c00', '#f9a825', '#2e7d32', '#1565c0', '#6a1b9a'] as const;

export const WIDTH_PRESETS = { pen: [12, 24, 48], pencil: [10, 20, 40], shade: [120, 200, 320] } as const;
export const OPACITY_PRESETS = { shade: [20, 35, 50] } as const;

/** What the sliders can be set to: from, to. */
export const WIDTH_RANGES = { pen: [4, 150], pencil: [4, 120], shade: [40, 600] } as const;
export const OPACITY_RANGE = [5, 100] as const;

export const DEFAULT_STYLES: Record<Tool, ToolStyle> = {
  pen: { colour: '#1a1a1a', width: 24, opacity: 100 },
  pencil: { colour: '#5b6570', width: 20, opacity: 80 },
  shade: { colour: '#f9a825', width: 200, opacity: 35 },
};
