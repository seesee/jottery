import type { DecryptedNote } from '../lib/types';
import { EditorSession, type EditorState } from '../lib/utils/editorSession';

/** A tab or window with a note open in its editor, as it was when it was loaded */
export function openInTab(note: DecryptedNote) {
  const { content, tags, attachments, syntaxLanguage, wordWrap, showPreview } = note;
  let held = { content, tags, attachments, syntaxLanguage, wordWrap, showPreview } as EditorState;
  const session = new EditorSession(note, { read: () => held, write: state => { held = state; } });
  return {
    /** Type a text in place of the one there, and let it save itself */
    async save(text: string) {
      held = { ...held, content: text };
      return session.save();
    },
  };
}
