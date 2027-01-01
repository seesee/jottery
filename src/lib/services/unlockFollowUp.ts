/**
 * What is done with the password that was just typed to unlock, while it is at hand. Whoever sees
 * to the account registers here (syncAccount.ts), as unlocking can't import what imports it.
 */

/** @returns Whether the account is one that version 1's key upkeep has nothing to do with */
type FollowUp = (password: string) => Promise<boolean>;

let followUp: FollowUp | undefined;

export function onUnlocked(run: FollowUp | undefined): void {
  followUp = run;
}

let isDone: Promise<boolean> | undefined;

/** It never delays the unlock, and never fails it */
export function followUnlock(password: string): Promise<boolean> {
  const done = (async () => {
    try {
      return await followUp?.(password) ?? false;
    } catch (error) {
      console.warn('[Unlock] Could not see to the account:', error);
      return false;
    }
  })();
  isDone = done;
  return done;
}

/** Once it is over. Undefined if no password was typed, as the app opened with a stored key */
export const accountSeen = (): Promise<unknown> | undefined => isDone;

/** For when the app locks */
export function forgetUnlock(): void {
  isDone = undefined;
}
