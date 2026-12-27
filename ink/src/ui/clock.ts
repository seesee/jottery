/** Where the user interface gets its time from, so that a test can say how it goes. */
export interface Clock {
  /** Milliseconds, from any beginning. */
  now(): number;
  /** Runs once, before the next frame is shown. */
  frame(run: () => void): number;
  cancelFrame(id: number): void;
  timeout(run: () => void, ms: number): number;
  cancelTimeout(id: number): void;
}

export function browserClock(view: Window): Clock {
  return {
    now: () => view.performance.now(),
    frame: run => view.requestAnimationFrame(run),
    cancelFrame: id => view.cancelAnimationFrame(id),
    timeout: (run, ms) => view.setTimeout(run, ms),
    cancelTimeout: id => view.clearTimeout(id),
  };
}
