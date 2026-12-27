# Ink drawings 2B: the drawing engine — Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** The shared drawing engine, complete and tested but not yet on screen: editing operations with undo, geometry, rendering, pen input rules and PNG export; plus the web sync fix a canvas save depends on.

**Architecture:** Everything is framework-free TypeScript in `ink/src/`, importing nothing from `node_modules`, `src/` or the DOM. The engine works on the `Drawing` from plan 2A, draws through a small 2D-context interface (a real canvas in a browser, a recording fake in tests) and takes pointer input as plain objects. Stored points are raw; smoothing happens when drawing. The canvas UI (toolbar, the web modal, insert and edit controls, Playwright) is plan 2C and builds on exactly these interfaces.

**Tech Stack:** TypeScript, Vitest (happy-dom; no canvas is available in tests).

**Spec:** `docs/superpowers/specs/2026-12-26-ink-drawings-design.md` (sections "The ink mode", "The drawing file" → Pixels, "How a drawing is saved", "What was tested"). Format contract: `docs/ink-format.md`.

## Global Constraints

- No change to the server, the sync protocol, or any stored or wire format. `docs/ink-format.md` is frozen: this plan must not need a change to it (rendering rules are added to it as a new section, which changes no file).
- `ink/` imports nothing from `node_modules`, `src/` or the DOM globals (`document`, `window`, `HTMLCanvasElement`); what it needs is passed in. `import type` for type-only imports.
- Everything is deterministic: no `Math.random`, no clock, no locale. The same drawing renders the same calls on every client (anti-goal: "a drawing looks different on web and iOS"). Ids and time come from injected functions.
- Stored coordinates are integers in tenths of a unit, x `0..10000`, y `0..14140`, pressure `0..255`, tilt `0..90`; every operation's result must pass `validateDrawing`. An operation that would exceed a limit in `LIMITS` is refused (returns `false`), never truncated silently.
- A stroke whose points an operation changes loses its unknown fields; untouched strokes, the page and the drawing keep theirs. Pieces of a split stroke get new ids.
- British English. Tests must not sleep or use the wall clock. Android untouched; `project.pbxproj` untouched.
- Commit after each task with `BEADS_SYNC_BRANCH=track git commit`; stage by path.
- Coverage thresholds in `vitest.config.ts` now include `ink/**` and must still pass.

## Review Focus

1. A drawing at the limits (20,000 strokes, or a stroke at 20,000 points): adding one more is refused and the session is unchanged; nothing throws on save.
2. Erasing or lassoing on a drawing that has strokes with unknown fields: untouched strokes keep them through undo and redo; changed ones drop them.
3. Pen input with a palm on the screen (a touch pointer down while a pen pointer is drawing, or just before): no stray stroke, and the pen stroke is not interrupted.
4. Export of a drawing so dense that 2 pixels per unit passes 2.5 MB: the scale drops until it fits, the ink chunk is identical at every scale, and a drawing that can't fit even at the floor is an error, not an oversized file.
5. A sync that reads a note, awaits, and writes it back while a swap lands in between: the swap's new reference and text survive.

---

### Task 1: Web sync can't overwrite a swap that lands mid-sync (`jottery-i4nc`)

**Files:**
- Modify: `src/lib/services/syncService.ts` (`processAcceptedNotes` ~:775, `processRemoteNote` ~:1320), `src/lib/services/noteRepository.ts` if a compare-and-write helper belongs there
- Test: `src/lib/services/syncService.protocol.test.ts`

**Interfaces:**
- Produces: a write-back that only applies if the note is still as the sync read it: inside one `readwrite` transaction, re-read the note and compare `contentHash`, encrypted `content` and attachment ids with what the sync based its result on.
  - `processAcceptedNotes` (bookkeeping only: synced marks, owed ids): if the note changed, apply the bookkeeping to the **current** note without touching its content, attachments or hash, and leave it marked as needing a push.
  - `processRemoteNote` (a pulled note replacing the local one): if the local note changed since it was read, don't overwrite; treat it as the conflict path already used when a remote update meets unsynced local edits.

- [ ] **Step 1: Write the failing tests:** `a swap during an accepted push keeps its new attachment and is pushed next time` (make the push reply resolve only after `noteService.replaceAttachment` has run; after the sync the note lists the new id, its text names it, and the next sync pushes it) and `a swap during a pull is not overwritten by the pulled note` (Review Focus 5). Use the suite's existing controllable fetch stub; no timers.
- [ ] **Step 2: Run** `npx vitest run src/lib/services/syncService.protocol.test.ts` — Expected: both FAIL (the note lists the old id after the sync).
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run** `npx vitest run src` and `npm run check` — Expected: pass.
- [ ] **Step 5: Commit** `fix(web): a sync never writes over a change made while it ran`, then `bd close jottery-i4nc`.

### Task 2: Editing a drawing, with undo

**Files:**
- Create: `ink/src/session.ts`, `ink/src/hit.ts`
- Test: `ink/src/session.test.ts`, `ink/src/hit.test.ts`
- Modify: `ink/src/index.ts`

**Interfaces (Produces):**

```ts
// hit.ts — all coordinates in tenths of a unit
export function strokesNear(drawing: Drawing, x: number, y: number, radius: number): string[];   // ids, drawing order
export function strokesInLasso(drawing: Drawing, polygon: number[]): string[];  // flat x,y; a stroke is in if most of its points are (≥ 50 %)
export function strokeBounds(stroke: Stroke): { x: number; y: number; w: number; h: number };   // includes half its width

// session.ts
export interface Affine { a: number; b: number; c: number; d: number; e: number; f: number } // x' = a·x + c·y + e, y' = b·x + d·y + f
export interface NewStroke { tool: Tool; colour: string; width: number; opacity: number; points: number[] } // flat absolute x,y,pressure,tilt
export interface Session {
  drawing(): Drawing;                     // always valid; a new object after every change
  readonly dirty: boolean;                // differs from the drawing it was opened with
  addStroke(stroke: NewStroke): string | null;       // id, or null if refused (limits, empty)
  eraseStrokes(ids: string[]): boolean;
  eraseArea(path: number[], radius: number): boolean; // flat x,y; removes points within radius of the path and splits strokes there
  transform(ids: string[], m: Affine): boolean;       // refused if any point would leave the page
  recolour(ids: string[], colour: string): boolean;
  duplicate(ids: string[], dx: number, dy: number): string[];  // new ids; [] if refused
  setPaper(paper: Paper): boolean;
  undo(): boolean;  redo(): boolean;
  readonly canUndo: boolean;  readonly canRedo: boolean;
}
export function openSession(drawing: Drawing, newId: () => string): Session;
```

Rules the tests pin:
- Points are rounded to integers and clamped to the page on `addStroke`; consecutive duplicate points are dropped; a stroke of one point is kept (a dot).
- `transform` scales `width` by the geometric mean of the matrix's scale factors, clamped to `1..2000`.
- A piece left by `eraseArea` with fewer than 1 point is dropped; each surviving piece has a new id, the original's style, and no unknown fields.
- Undo and redo are unlimited and restore drawings exactly (deep-equal, unknown fields included); a new change clears redo. A refused operation adds no undo step and leaves `drawing()` the same object.
- `dirty` is false again after undoing back to the start.
- Every `drawing()` passes `validateDrawing` (assert in a shared test helper after every operation in every test).

- [ ] **Step 1: Write the failing tests** for each rule above, plus Review Focus 1 (build a drawing at `LIMITS.strokes`; `addStroke` returns `null`; a stroke of `LIMITS.pointsPerStroke + 1` points is refused; a drawing at `LIMITS.points`) and Review Focus 2.
- [ ] **Step 2: Run** `npx vitest run ink/src/session.test.ts ink/src/hit.test.ts` — Expected: FAIL (modules missing).
- [ ] **Step 3: Implement.** Snapshots of the stroke array per undo step are fine (strokes are shared by reference between steps; never mutate one).
- [ ] **Step 4: Run** `npx vitest run ink` and `npm run check` — Expected: pass.
- [ ] **Step 5: Commit** `feat(ink): edit a drawing, with undo`.

### Task 3: Geometry: curves, outlines, shapes, straightening

**Files:**
- Create: `ink/src/geometry.ts`
- Test: `ink/src/geometry.test.ts`
- Modify: `ink/src/index.ts`

**Interfaces (Produces):**

```ts
export interface Sample { x: number; y: number; w: number }     // centre-line point and full width there, tenths of a unit (not rounded)
export function centreLine(stroke: Stroke): Sample[];           // smoothed, resampled
export function outline(samples: Sample[]): number[];           // closed polygon, flat x,y, round caps and joins
export type ShapeKind = 'line' | 'arrow' | 'rectangle' | 'ellipse';
export function shapePoints(kind: ShapeKind, x0: number, y0: number, x1: number, y1: number): number[]; // flat x,y,pressure,tilt; pressure 128, tilt 0
export function straighten(points: number[]): { kind: 'line' | 'rectangle' | 'ellipse'; points: number[] } | null; // flat x,y,p,t in and out
```

Rules:
- Width at a point (the renderer's contract, to be written into `docs/ink-format.md` under a new "Rendering" section in Task 4): pen `width × (0.35 + 0.65 × p/255)`; pencil `width × 0.6 × (1 + tilt/90)`; shade `width × (1 + tilt/90)`, pressure ignored.
- `centreLine` passes through the first and last stored points, uses a Catmull-Rom (centripetal) spline through the stored points, and resamples so that no segment is longer than 4 tenths at flatness that keeps the curve within 1 tenth of the spline. A 1-point stroke gives one sample; a 2-point stroke a straight line. (The spike found about 70 points a second from a pen sampling at 240: joined by straight lines it looks angular.)
- `outline` of a single sample is a circle approximated by ≥ 16 points; the polygon is non-self-intersecting for a straight stroke and contains every sample's centre.
- `shapePoints`: a line is its 2 end points; an arrow is the line plus a head of two segments at ±25° whose length is 12 % of the line, clamped to `60..300` tenths, drawn as one continuous path (tip → shaft start → tip → barb → tip → barb); a rectangle is 5 points (closed); an ellipse is 64 points plus the closing one. All clamped to the page.
- `straighten` (hold to straighten): returns a line when every point is within 4 % of the stroke's length from the chord; a rectangle or ellipse when the stroke closes on itself (ends within 15 % of the bounding diagonal) and its points fit that shape's boundary within 8 % of the diagonal — the better fit wins, and a tie goes to the ellipse; otherwise `null`. Strokes shorter than 100 tenths never straighten.

- [ ] **Step 1: Write the failing tests:** width formulas at pressure 0, 128, 255 and tilt 0, 45, 90; `centreLine` end points, maximum segment length, and that a right-angle corner of three points stays within 1 tenth of the spline; `outline` area of a straight constant-width stroke within 2 % of `length × width + π × (width/2)²`; each shape's point count and corners; `straighten` on a hand-wobbled line (deterministic offsets), a rough rectangle, a rough ellipse, a spiral (`null`) and a short tick (`null`).
- [ ] **Step 2: Run** `npx vitest run ink/src/geometry.test.ts` — Expected: FAIL.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run** `npx vitest run ink` and `npm run check` — Expected: pass.
- [ ] **Step 5: Commit** `feat(ink): curves, outlines, shapes and straightening`.

### Task 4: Rendering and export

**Files:**
- Create: `ink/src/render.ts`, `ink/src/export.ts`, `ink/src/fakeContext.ts` (test helper, recording calls)
- Test: `ink/src/render.test.ts`, `ink/src/export.test.ts`
- Modify: `ink/src/index.ts`, `docs/ink-format.md` (new section "Rendering": the width formulas, layer order, paper colours and line spacing, the crop margin and pixel scale; state that it changes no file)

**Interfaces (Produces):**

```ts
export interface Context2D {   // the subset of CanvasRenderingContext2D the engine uses
  save(): void; restore(): void;
  setTransform(a: number, b: number, c: number, d: number, e: number, f: number): void;
  beginPath(): void; moveTo(x: number, y: number): void; lineTo(x: number, y: number): void; closePath(): void;
  arc(x: number, y: number, r: number, a0: number, a1: number): void;
  fill(): void; stroke(): void; fillRect(x: number, y: number, w: number, h: number): void;
  fillStyle: string; strokeStyle: string; lineWidth: number; globalAlpha: number;
}
export interface View { scale: number; dx: number; dy: number }   // device px = unit × scale + d
export interface Box { x: number; y: number; w: number; h: number } // units
export const PAPER_COLOUR = '#ffffff';
export const RULE_COLOUR = '#c9d4e3';
export function renderPaper(ctx: Context2D, paper: Paper, box: Box, view: View): void;
export function renderStrokes(ctx: Context2D, strokes: Stroke[], view: View): void;  // shade strokes first, then pen and pencil, each group in drawing order
export function renderDrawing(ctx: Context2D, drawing: Drawing, box: Box, view: View): void;
export function inkBox(drawing: Drawing): Box;   // ink bounds plus a 24-unit margin, clipped to the page; an empty drawing gives { x: 0, y: 0, w: 1000, h: 300 }

export type Rasterise = (widthPx: number, heightPx: number, paint: (ctx: Context2D) => void) => Promise<Uint8Array>; // PNG bytes
export const MAX_DRAWING_BYTES = 2_500_000;
export class DrawingTooLargeError extends Error {}
export function exportDrawing(drawing: Drawing, rasterise: Rasterise, codec: InkCodec, maxBytes?: number): Promise<Uint8Array>;
```

Rules:
- One stroke is one filled outline polygon at `globalAlpha = opacity / 100`, so a shade stroke is even however it crosses itself, and a second stroke over it darkens (spec, "Shade"). Pencil is the same fill at `opacity × (0.55 + 0.45 × mean pressure / 255)`; no random texture.
- Paper is opaque `PAPER_COLOUR`. Ruled: horizontal lines every 40 units from y = 80; grid: lines every 40 units both ways; dots: radius-1.2-unit dots every 40 units. All in `RULE_COLOUR`, 1 unit wide, drawn only inside `box`.
- `exportDrawing` paints `inkBox` at 2 px per unit, calls `writeInk`, and if the result is over `maxBytes` retries at the previous scale × 0.8, down to 0.5 px per unit; below that it throws `DrawingTooLargeError`. It also throws that error if `writeInk` throws `RangeError` (payload over 8 MiB). Width and height are whole pixels ≥ 1.

- [ ] **Step 1: Write the failing tests** with the recording context: shade drawn before pen whatever the stroke order; one `fill` per stroke with the right alpha and colour; paper line counts for each kind inside a box; `inkBox` for empty, single-dot and edge-touching drawings; `exportDrawing` with a fake `rasterise` returning a PNG whose IDAT size is proportional to pixel count (build with `testPng.ts`): fits first time at 2 px; shrinks to fit (Review Focus 4 — assert the decoded `joIK` drawing is deep-equal at each scale and the result ≤ `maxBytes`); throws `DrawingTooLargeError` at the floor; throws it for an over-size payload.
- [ ] **Step 2: Run** `npx vitest run ink/src/render.test.ts ink/src/export.test.ts` — Expected: FAIL.
- [ ] **Step 3: Implement**, and write the "Rendering" section of `docs/ink-format.md`.
- [ ] **Step 4: Run** `npx vitest run ink` and `npm run check` — Expected: pass.
- [ ] **Step 5: Commit** `feat(ink): draw a drawing and export it as a PNG that fits`.

### Task 5: Pen input

**Files:**
- Create: `ink/src/input.ts`
- Test: `ink/src/input.test.ts`
- Modify: `ink/src/index.ts`, `ink/README.md` (the module map and what plan 2C consumes)

**Interfaces (Produces):**

```ts
export type ToolChoice = 'pen' | 'pencil' | 'shade' | 'eraser' | 'area-eraser' | 'lasso' | ShapeKind;
export interface ToolStyle { colour: string; width: number; opacity: number }
export interface InkPointer {
  id: number; type: 'pen' | 'touch' | 'mouse';
  x: number; y: number;            // device pixels relative to the canvas
  pressure: number;                // 0..1, as Pointer Events report
  tiltX: number; tiltY: number;    // degrees, as Pointer Events report
  buttons: number;                 // 32 = pen eraser end, 2 = barrel button
  time: number;                    // ms, from the event; the engine never reads a clock
}
export interface InputState {
  tool: ToolChoice;
  styles: Record<'pen' | 'pencil' | 'shade', ToolStyle>;
  fingerDraws: boolean;            // "draw with finger" toggle
  view: View;
  selection: string[];             // lasso result
  preview: Stroke | null;          // the stroke being drawn, for the renderer
  lassoPath: number[];             // while lassoing
}
export interface Input {
  readonly state: InputState;
  setTool(tool: ToolChoice): void;
  setStyle(tool: 'pen' | 'pencil' | 'shade', style: ToolStyle): void;
  setFingerDraws(on: boolean): void;
  down(p: InkPointer): void; move(p: InkPointer): void; up(p: InkPointer): void; cancel(p: InkPointer): void;
  wheel(x: number, y: number, deltaX: number, deltaY: number, zoom: boolean): void;
  moveSelection(dx: number, dy: number): boolean; scaleSelection(factor: number): boolean;
  recolourSelection(colour: string): boolean; duplicateSelection(): boolean; deleteSelection(): boolean;
}
export const HOLD_TO_STRAIGHTEN_MS = 450;
export function openInput(session: Session, view: View, canvas: { width: number; height: number }, onChange: () => void): Input;
```

Rules:
- A pen draws with the current tool. Pen pressure `p` is stored as `round(p × 255)` (a pen reporting 0 while down stores 1); mouse and finger store 128. Tilt is `round(min(90, hypot(tiltX, tiltY)))`.
- Touch: one finger pans and two fingers pinch-zoom (scale clamped so the page is between 0.25× and 8× of fit-width; the page can't be panned wholly out of view). With `fingerDraws`, one finger draws and two pan and zoom. A second finger landing while one is drawing cancels that stroke (no stroke added).
- Palm rejection (Review Focus 3): while a pen pointer is down, and for 500 ms (by event `time`) after it lifts, touch pointers are ignored entirely. A touch pan in progress when the pen comes down is cancelled.
- A pen with `buttons & 32` or `buttons & 2` at `down` erases by stroke for that stroke, whatever the tool.
- `eraser` removes every stroke within its radius as the pointer moves, as one undo step per pointer-down-to-up; `area-eraser` collects the path and calls `eraseArea` once on up.
- Shapes: `down` to `up` defines the two corners; `preview` updates on move.
- Hold to straighten: with pen, pencil or shade, if the pointer has moved less than 6 tenths for `HOLD_TO_STRAIGHTEN_MS` (by event `time`, checked on the next `move` or on `up`) and `straighten` returns a shape, the preview becomes that shape and `up` commits it.
- Lasso: `down`…`up` collects `lassoPath`, then `selection = strokesInLasso(...)`; `down` inside the selection's bounds then drags it (`transform`), outside clears it. The five selection methods each make one undo step and return `false` with nothing selected.
- `cancel` discards the stroke in progress and adds no undo step. `onChange` fires whenever `state` or the session's drawing changes.

- [ ] **Step 1: Write the failing tests** for every rule, driving `down/move/up` with hand-built `InkPointer`s and explicit `time`s.
- [ ] **Step 2: Run** `npx vitest run ink/src/input.test.ts` — Expected: FAIL.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run** `npx vitest run` (whole suite, coverage thresholds), `npm run check`, `npm run build`, and in `webview-bundles/` `npm run check:dist` — Expected: pass; `dist/` unchanged.
- [ ] **Step 5: Commit** `feat(ink): pen, finger and mouse input`.
