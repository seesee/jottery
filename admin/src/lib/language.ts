// The language someone chose for the dashboards. Both share it, and it is kept in
// localStorage so it lasts between visits (it is no secret, unlike the session).

import { locale } from 'svelte-i18n';

const LANGUAGE_STORAGE_KEY = 'admin_language';

/** The language chosen on an earlier visit, if any. */
export function storedLanguage(): string | null {
  return localStorage.getItem(LANGUAGE_STORAGE_KEY);
}

/** Switches the interface to `code` and remembers it. */
export function chooseLanguage(code: string): void {
  locale.set(code);
  localStorage.setItem(LANGUAGE_STORAGE_KEY, code);
}
