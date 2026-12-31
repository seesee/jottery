/**
 * The points of a sync at which something can come in between: after each transaction, and
 * after each request once the server has answered it. A test mocks db.ts with `watched`.
 */
type Database = typeof import('../lib/services/db');

/** `reading` is a point only for what others do. A stop there is one after what came before it */
export type Point = 'request' | 'writing' | 'reading';

export const points = { pass: undefined as undefined | ((point: Point) => Promise<void>), isClosed: false };

/** What everything fails with once the app is closed */
export class Closed extends Error {}

export function watched(db: Database): Database {
  const passing = <Args extends unknown[], Result>(run: (...args: Args) => Promise<Result>, point: Point) => async (...args: Args) => {
    if (points.isClosed) throw new Closed();
    const result = await run(...args);
    await points.pass?.(point);
    return result;
  };
  return {
    ...db,
    writeTogether: passing(db.writeTogether as never, 'writing') as Database['writeTogether'],
    readTogether: passing(db.readTogether as never, 'reading') as Database['readTogether'],
  };
}

export function reset(): void {
  points.pass = undefined;
  points.isClosed = false;
}

/** Close the app at a point, by its number, and see to it that nothing of it goes on */
export function closeAt(point: number): void {
  let passed = 0;
  points.pass = async kind => {
    if (kind === 'reading' || ++passed < point) return;
    points.isClosed = true;
    points.pass = undefined;
    throw new Closed();
  };
}

/** Do something once, at a point */
export function actAt(point: number, act: () => Promise<unknown>): void {
  let passed = 0;
  points.pass = async () => {
    if (++passed !== point) return;
    points.pass = undefined;
    await act();
  };
}

/**
 * The points worth acting at, by their numbers. After a read, that is one whose finding is
 * about to be stored: between two reads, it is as if it happened before the first.
 */
export const worthActingAt = (all: Point[]): number[] =>
  all.flatMap((point, index) => point !== 'reading' || all[index + 1] === 'writing' ? [index + 1] : []);
