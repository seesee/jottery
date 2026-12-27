import { describe, it, expect, beforeEach, afterEach, vi } from 'vitest';
import { focusDrawing } from './focusDrawing';

describe('focusDrawing', () => {
  const button = (id: string) => {
    const element = document.createElement('button');
    element.dataset.drawingId = id;
    return element;
  };
  const fallback = vi.fn();
  /** Mutation observers report in a microtask, or later in some */
  const observed = () => new Promise<void>(resolve => {
    new MutationObserver((_, observer) => { observer.disconnect(); resolve(); }).observe(document.body, { childList: true });
    document.body.append(document.createElement('i'));
  });

  beforeEach(() => vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout'] }));
  afterEach(() => {
    vi.useRealTimers();
    document.body.replaceChildren();
  });

  it('focuses the button of that drawing', () => {
    document.body.append(button('a'), button('b'));
    focusDrawing('b', fallback);
    expect((document.activeElement as HTMLElement).dataset.drawingId).toBe('b');
  });

  it('waits for one that is still to be made', async () => {
    focusDrawing('b', fallback);
    document.body.append(button('b'));
    await observed();
    expect((document.activeElement as HTMLElement).dataset.drawingId).toBe('b');
    vi.runAllTimers();
    expect(fallback).not.toHaveBeenCalled();
  });

  it('goes elsewhere if there is none in time', () => {
    focusDrawing('b', fallback);
    vi.runAllTimers();
    expect(fallback).toHaveBeenCalledTimes(1);
  });

  it('leaves the focus where the user has put it meanwhile', async () => {
    focusDrawing('b', fallback);
    const field = document.body.appendChild(document.createElement('input'));
    field.focus();
    document.body.append(button('b'));
    await observed();
    vi.runAllTimers();
    expect(document.activeElement).toBe(field);
    expect(fallback).not.toHaveBeenCalled();
  });
});
