/**
 * Date formatting utilities using Intl API for proper i18n and timezone support
 */

import { derived, type Readable } from 'svelte/store';
import { locale } from 'svelte-i18n';
import { settings } from '../stores/appStore';

/**
 * Internal function to format dates with locale and timezone
 */
function _formatDate(
  date: Date | string,
  currentLocale: string,
  timezone: string,
  options?: Intl.DateTimeFormatOptions
): string {
  const dateObj = typeof date === 'string' ? new Date(date) : date;

  // If dateStyle or timeStyle is provided, don't use individual date/time components
  // as they cannot be combined (Intl.DateTimeFormat limitation)
  const useStyleOptions = options?.dateStyle || options?.timeStyle;

  const formatOptions: Intl.DateTimeFormatOptions = useStyleOptions
    ? {
        timeZone: timezone === 'local' ? undefined : timezone,
        ...options,
      }
    : {
        year: 'numeric',
        month: '2-digit',
        day: '2-digit',
        hour: '2-digit',
        minute: '2-digit',
        timeZone: timezone === 'local' ? undefined : timezone,
        ...options,
      };

  return new Intl.DateTimeFormat(currentLocale, formatOptions).format(dateObj);
}

/**
 * Create a reactive formatted date store
 */
export function formatDate(date: Date | string, options?: Intl.DateTimeFormatOptions): Readable<string> {
  return derived([locale, settings], ([$locale, $settings]) => {
    const currentLocale = $locale || 'en-GB';
    const timezone = $settings.timezone || 'local';
    return _formatDate(date, currentLocale, timezone, options);
  });
}

/**
 * Format a date as full date and time
 */
export function formatDateTime(date: Date | string): Readable<string> {
  return formatDate(date, {
    year: 'numeric',
    month: '2-digit',
    day: '2-digit',
    hour: '2-digit',
    minute: '2-digit',
    second: '2-digit',
  });
}
