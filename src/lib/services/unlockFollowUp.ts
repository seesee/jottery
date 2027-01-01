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

let isDone: Promise<boolean> = Promise.resolve(false);

/** It never delays the unlock, and never fails it */
export function followUnlock(password: string): Promise<boolean> {
  isDone = (async () => {
    try {
      return await followUp?.(password) ?? false;
    } catch (error) {
      console.warn('[Unlock] Could not see to the account:', error);
      return false;
    }
  })();
  return isDone;
}

/** Once it is over. The first sync of a device that hasn't joined waits for it, as what it uploads could settle what the account becomes */
export const accountSeen = (): Promise<unknown> => isDone;
