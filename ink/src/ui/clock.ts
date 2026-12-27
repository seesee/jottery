/** What the user interface waits by, so that a test can say how time goes. */
export interface Clock {
  /** Runs once, before the next frame is shown. */
  frame(run: () => void): number;
  cancelFrame(id: number): void;
  timeout(run: () => void, ms: number): number;
  cancelTimeout(id: number): void;
}

export function browserClock(view: Window): Clock {
  return {
    frame: run => view.requestAnimationFrame(run),
    cancelFrame: id => view.cancelAnimationFrame(id),
    timeout: (run, ms) => view.setTimeout(run, ms),
    cancelTimeout: id => view.clearTimeout(id),
  };
}
