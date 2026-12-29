<script lang="ts">
  /** In place of InkCanvasHost, for tests: happy-dom has no canvas. Says what it was given. */
  import type { Drawing } from '../../ink/src';

  export let drawing: Drawing;
  export let readOnly: boolean = false;
  export const handleKey = (_event: KeyboardEvent) => false;
</script>

<div data-testid="ink-stub" data-strokes={drawing.strokes.map(({ id }) => id).join()} data-read-only={readOnly}></div>
