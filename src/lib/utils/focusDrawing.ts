/** How long the preview or the editor may take to show a drawing that was just saved */
const LIMIT_MS = 3000;

/**
 * Give the focus to a drawing's edit button. After a save the image is made anew, and its
 * button once the file was read, so this waits for it, unless the user goes elsewhere.
 * @param otherwise - Called if there is no such button in time
 */
export function focusDrawing(attachmentId: string, otherwise: () => void): void {
  const find = () => document.querySelector<HTMLElement>(`[data-drawing-id="${CSS.escape(attachmentId)}"]`);
  const button = find();
  if (button) {
    button.focus();
    return;
  }

  const begun = document.activeElement;
  // What had the focus may be replaced as well, which leaves it with the page
  const isElsewhere = () => document.activeElement !== begun && document.activeElement !== document.body;

  const observer = new MutationObserver(() => {
    const made = find();
    if (!made && !isElsewhere()) return;
    stop();
    if (!isElsewhere()) made?.focus();
  });
  const timer = setTimeout(() => {
    stop();
    if (!isElsewhere()) otherwise();
  }, LIMIT_MS);
  const stop = () => {
    observer.disconnect();
    clearTimeout(timer);
  };
  observer.observe(document.body, { childList: true, subtree: true });
}
