/**
 * Adding tags to a note's list. Every client follows the same rule: a tag keeps
 * the case it was typed in, and two tags that differ only in case are the same
 * tag, so adding one when the other is there changes nothing.
 */

import { localeEquals } from './stringUtils';

/** True if the list already has this tag, whatever its case */
export function hasTag(tags: readonly string[], tag: string): boolean {
  return tags.some(existing => localeEquals(existing, tag));
}

/**
 * The list with these tags added, each trimmed, skipping empty ones and any the
 * list already has in another case. The tags already there keep their place and
 * their case. Returns the same array if nothing was added.
 */
export function addTags(tags: string[], toAdd: readonly string[]): string[] {
  let result = tags;
  for (const candidate of toAdd) {
    const tag = candidate.trim();
    if (tag && !hasTag(result, tag)) {
      result = [...result, tag];
    }
  }
  return result;
}
