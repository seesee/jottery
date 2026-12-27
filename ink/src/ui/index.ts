/**
 * What a host needs to show a drawing on the screen, besides ink.css. The engine is
 * in ../index.ts, which knows nothing of the DOM.
 */
export { browserClock } from './clock';
export type { Clock } from './clock';
export { mountSurface } from './surface';
export type { Surface, SurfaceOptions } from './surface';
export { handleInkKey, mountToolbar } from './toolbar';
export type { Toolbar, ToolbarLabels, ToolbarOptions } from './toolbar';
export { DEFAULT_STYLES, INK_PALETTE, OPACITY_PRESETS, WIDTH_PRESETS } from './palette';
