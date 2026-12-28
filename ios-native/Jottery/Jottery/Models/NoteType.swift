import Foundation

/// The kinds of note there are, each stored as the note's syntax language.
enum NoteType {
    /// What a note is unless something says otherwise.
    static let fallback = "markdown"

    /// Pages to draw on (see `DrawingNoteText`).
    static let drawing = "drawing"

    static let all = [
        "markdown", "calc", "outliner", drawing, "javascript", "typescript", "python",
        "perl", "json", "xml", "css", "bash", "sql", "plain",
    ]

    /// What new notes can be by default. A drawing is made with New drawing.
    static let forNewNotes = all.filter { $0 != drawing }

    /// Whether a note may become one of another type. A drawing shows its pages and
    /// no other text, so one with text can't become one.
    static func canChange(_ content: String, to type: String) -> Bool {
        type != drawing || DrawingNoteText.isOnlyPages(content)
    }

    /// The language names are the same in every language.
    static func name(of type: String) -> String {
        type == drawing ? L.drawingTypeName : type.capitalized
    }
}
