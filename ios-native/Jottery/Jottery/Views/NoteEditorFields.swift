import Foundation

/// The parts of a note the editor changes. Everything else (pins, locks,
/// attachments, sync state) belongs to whatever changed it last, so a save applies
/// these onto the note as it stands then, not as it stood when the editor opened.
struct NoteEditorFields: Equatable {
    let noteId: String
    var content: String
    var tags: [String]
    var syntaxLanguage: String
    var wordWrap: Bool
    var color: String?
    var showPreview: Bool

    init(note: DecryptedNote) {
        noteId = note.id
        content = note.content
        tags = note.tags
        syntaxLanguage = note.syntaxLanguage
        wordWrap = note.wordWrap
        color = note.color
        showPreview = note.showPreview
    }

    func applied(to note: DecryptedNote) -> DecryptedNote {
        var updated = note
        // The pages of a drawing are saved by themselves (see `DrawingPages`), and the
        // editor may not have heard of the last change.
        let isDrawing = syntaxLanguage == NoteType.drawing && note.syntaxLanguage == NoteType.drawing
        if !isDrawing { updated.content = content }
        updated.tags = tags
        updated.syntaxLanguage = syntaxLanguage
        updated.wordWrap = wordWrap
        updated.color = color
        updated.showPreview = showPreview
        return updated
    }

    /// `note` with only the settings that were changed since `base`.
    func settings(over base: Self, on note: DecryptedNote) -> DecryptedNote {
        var updated = note
        if syntaxLanguage != base.syntaxLanguage { updated.syntaxLanguage = syntaxLanguage }
        if wordWrap != base.wordWrap { updated.wordWrap = wordWrap }
        if color != base.color { updated.color = color }
        if showPreview != base.showPreview { updated.showPreview = showPreview }
        return updated
    }

    /// With references to replaced attachments, given by old id, moved to the new
    /// ones. It goes for the editor and its baseline alike, so that a replace
    /// isn't taken for an edit, nor for a change from elsewhere.
    ///
    /// The editor asks this at every key press for as long as the app is unlocked
    /// after a replace, so text that holds no old id isn't gone through.
    func following(
        _ replaced: [String: String],
        rewriting rewrite: (String, [String: String]) -> String = { NoteCombining.content($0, followingCopies: $1) }
    ) -> Self {
        guard NoteCombining.mayName(replaced.keys, in: content) else { return self }
        var followed = self
        followed.content = rewrite(content, replaced)
        return followed
    }

    /// What to do when the stored note changes while it's open.
    enum Reconciliation: Equatable {
        /// Nothing new: it's the editor's own save coming back.
        case nothing
        /// No unsaved edits, so show what arrived.
        case adopt
        /// There are unsaved edits. They stay, and what arrived goes into version
        /// history, so the save that follows doesn't lose it.
        case keepEdits
    }

    /// `baseline` is what the editor last loaded or saved. Only a difference from
    /// that is a user's edit: a difference from the live note may just mean the
    /// note changed elsewhere.
    static func reconcile(editor: Self, baseline: Self, incoming: Self) -> Reconciliation {
        if incoming == baseline || incoming == editor { return .nothing }
        return editor == baseline ? .adopt : .keepEdits
    }
}
