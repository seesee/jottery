/** Props for `mount` that a test can change afterwards, as a parent component would */
export function reactiveProps<T extends object>(initial: T): T {
  const props = $state(initial);
  return props;
}
