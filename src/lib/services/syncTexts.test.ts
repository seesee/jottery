/** Nothing that stops the sync, a joining or a move is shown without words for it */
import { readFileSync } from 'node:fs';
import { describe, expect, it } from 'vitest';
import { lookUpText } from '../../test/texts';
import { HELD_TEXTS, heldText, PASSWORD_TEXTS, shownName, STOP_TEXTS, stopText, TROUBLE_TEXTS, UNVERIFIED_TEXTS, unverifiedText } from './syncTexts';

/** The members of a union as the source has them, so that one that is added is missed here at once */
function membersOf(file: string, type: string): string[] {
  const source = readFileSync(`src/lib/${file}.ts`, 'utf8');
  const body = source.split(`export type ${type} =`)[1].split(';')[0].replace(/\/\/.*$/gm, '');
  return [...body.matchAll(/'(\w+)'/g)].map(([, member]) => member);
}

/** Words that only the code uses */
const OURS = /\b(sealed|generation|legacy|token|rev|join(ed|ing|s)?|vault key|sync key|master key)\b/i;
const spoken = (key: string) => {
  const text = lookUpText(key);
  expect(text, key).toBeTruthy();
  expect(text, key).not.toMatch(OURS);
};

describe('each reason has words', () => {
  const reasons = [...membersOf('services/sealedRun', 'StopReason'), ...membersOf('services/sealedJoin', 'JoinStop'), ...membersOf('services/sealedMove', 'MoveStop'), 'updateApp'];

  it.each(reasons)('%s: what happened, and what to do', reason => {
    expect(Object.keys(STOP_TEXTS)).toContain(reason);
    const { title, body } = stopText(reason as keyof typeof STOP_TEXTS);
    spoken(title);
    spoken(body);
  });
  it('there are no more than these', () => expect(new Set(Object.keys(STOP_TEXTS))).toEqual(new Set(reasons)));

  it.each(membersOf('types/sync', 'MoveTrouble'))('%s, for something that can\'t be converted', reason => spoken(TROUBLE_TEXTS[reason as keyof typeof TROUBLE_TEXTS]));
  it.each(membersOf('types/sync', 'PasswordCase'))('%s, for another password', found => {
    const { title, body } = PASSWORD_TEXTS[found as keyof typeof PASSWORD_TEXTS];
    spoken(title);
    spoken(body);
  });
});

describe('an item that isn\'t in step', () => {
  // `content` stands for a field that can't be written down, `aBody` for any way in which one doesn't open
  it.each([...Object.keys(HELD_TEXTS), 'content', 'constructor'])('isn\'t uploaded: %s', reason => spoken(heldText({ reason })));
  it.each([...Object.keys(UNVERIFIED_TEXTS), 'aBody', 'constructor'])('can\'t be verified: %s', reason => spoken(unverifiedText({ reason })));
});

describe('another device\'s name', () => {
  it.each([
    ['Chris\'s iPhone', 'Chris\'s iPhone'],
    ['a\u202egnp.exe', 'agnp.exe'],
    ['two\nlines\u0000', 'twolines'],
    ['\u200f \u2066', ''],
    ['x'.repeat(300), 'x'.repeat(80)],
    ['\u{1f4f1}'.repeat(300), '\u{1f4f1}'.repeat(80)],
    ['a\u00adb\u{e0041}c\ud800', 'abc'],
  ])('%j is shown as %j', (name, shown) => expect(shownName(name)).toBe(shown));
});
