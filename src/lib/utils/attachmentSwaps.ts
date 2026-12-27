import type { Attachment } from '../types';

/**
 * Which of a note's attachments had another put in their place, as saving a drawing does.
 * The new one is at the old one's place in the list, and in the text.
 *
 * @param before - The list as it was
 * @param after - The note as it is now
 * @returns The new attachment for each old id
 */
export function findSwaps(
  before: readonly Attachment[],
  after: { content: string; attachments: readonly Attachment[] }
): Map<string, Attachment> {
  const swaps = new Map<string, Attachment>();
  const wasThere = new Set(before.map(({ id }) => id));
  const isThere = new Set(after.attachments.map(({ id }) => id));
  const isShown = ({ id }: Attachment) => after.content.includes(`attachment:${id}`);

  // Those in both lists divide each into runs. Two runs match if they are as long.
  const runs = (list: readonly Attachment[], isInBoth: (id: string) => boolean) => {
    const found: Attachment[][] = [[]];
    for (const attachment of list) {
      if (isInBoth(attachment.id)) found.push([]);
      else found[found.length - 1].push(attachment);
    }
    return found;
  };
  const gone = runs(before, id => isThere.has(id));
  const added = runs(after.attachments, id => wasThere.has(id));

  gone.forEach((run, i) => {
    // At the end of the list, more may have been added since
    const isLast = i === gone.length - 1;
    const candidates = added[i] ?? [];
    if (isLast ? candidates.length < run.length : candidates.length !== run.length) return;
    run.forEach((old, j) => {
      if (old.mimeType === candidates[j].mimeType && isShown(candidates[j]) && !isShown(old)) {
        swaps.set(old.id, candidates[j]);
      }
    });
  });
  return swaps;
}
