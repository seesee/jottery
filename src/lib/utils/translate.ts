/**
 * Translation for modules that are not components (renderers, resolvers).
 *
 * Uses the app's current locale. Before i18n is initialised (unit tests, or
 * anything that runs that early) it reads the primary locale, en-GB, so callers
 * never see a raw key and never need an English copy of their own.
 */

import { get } from 'svelte/store';
import { _ } from 'svelte-i18n';
import enGB from '../../locales/en-GB.json';

type Values = Record<string, string | number>;

function lookUp(key: string): string | undefined {
  let node: unknown = enGB;
  for (const part of key.split('.')) {
    if (typeof node !== 'object' || node === null) return undefined;
    node = (node as Record<string, unknown>)[part];
  }
  return typeof node === 'string' ? node : undefined;
}

export function translate(key: string, values?: Values): string {
  try {
    return get(_)(key, values ? { values } : undefined);
  } catch {
    const text = lookUp(key) ?? key;
    return values ? text.replace(/\{(\w+)\}/g, (match, name) => (name in values ? String(values[name]) : match)) : text;
  }
}
