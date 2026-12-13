// How the dashboards write quantities.

const UNITS = ['B', 'KB', 'MB', 'GB', 'TB', 'PB'];

/** A size in bytes, in the largest unit that keeps the number at 1 or more. */
export function formatBytes(bytes: number): string {
  if (!(bytes > 0)) {
    return '0 B';
  }
  const unit = Math.min(Math.max(Math.floor(Math.log(bytes) / Math.log(1024)), 0), UNITS.length - 1);
  return `${parseFloat((bytes / Math.pow(1024, unit)).toFixed(2))} ${UNITS[unit]}`;
}
