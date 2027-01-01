/** The English texts, for tests that look for what a person reads */
import { readFileSync } from 'node:fs';

const texts = JSON.parse(readFileSync('src/locales/en-GB.json', 'utf8')) as Record<string, unknown>;

export function lookUpText(key: string): string | undefined {
  const found = key.split('.').reduce<unknown>((node, part) => (node as Record<string, unknown> | undefined)?.[part], texts);
  return typeof found === 'string' ? found : undefined;
}
