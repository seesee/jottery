import Foundation

/// In-memory decrypted note — never persisted.
/// Created by `NoteRepository` from a `NoteRecord`.
struct DecryptedNote: Identifiable, Equatable, Hashable {
    let id: String
    var createdAt: Date
    var modifiedAt: Date
    var syncedAt: Date?
    var content: String                // Decrypted plaintext
    var tags: [String]                 // Decrypted tag array
    var attachments: [AttachmentRef]
    var pinned: Bool
    var archived: Bool
    var archivedAt: Date?
    var locked: Bool
    var lockedAt: Date?
    var deleted: Bool
    var deletedAt: Date?
    var version: Int
    var wordWrap: Bool
    var syntaxLanguage: String
    var showPreview: Bool
    var color: String?
    var contentHash: String?
    var parentHash: String?
    var hashChain: [String]
    var needsSync: Bool
    var decryptedAt: Date              // When this was decrypted (cache management)

    /// The note's title by the rule every client follows
    /// (docs/note-title-fixture.json): a `t:` or `title:` tag, or else the first
    /// non-empty line without its markdown. Wiki links and the alphabetical sort
    /// go by this, whole. Empty when the note has no title.
    var linkTitle: String { Self.linkTitle(content: content, tags: tags) }

    /// What the list and the editor show: the title cut to 80 characters, or a
    /// placeholder when there is none. Not for links or sorting.
    var title: String { Self.displayTitle(content: content, tags: tags) }

    static func displayTitle(content: String, tags: [String]) -> String {
        let title = linkTitle(content: content, tags: tags)
        return title.isEmpty ? L.noteUntitled : String(title.prefix(80))
    }

    static func linkTitle(content: String, tags: [String]) -> String {
        // Only the first title tag counts; an empty one leaves it to the content.
        if let tag = tags.first(where: isTitleTag), let value = titleTagValue(tag), !value.isEmpty {
            return value
        }
        // Lines end at a line feed. Foundation's split works in UTF-16, so a
        // carriage return before it stays on the line, as whitespace.
        let firstLine = content.components(separatedBy: "\n")
            .first { !$0.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty } ?? ""
        return firstLine.trimmingCharacters(in: .whitespacesAndNewlines)
            .replacingOccurrences(of: #"^#+\s*"#, with: "", options: .regularExpression)
            .replacingOccurrences(of: "**", with: "")
            .replacingOccurrences(of: "__", with: "")
            .replacingOccurrences(of: "*", with: "")
            .replacingOccurrences(of: "_", with: "")
            .replacingOccurrences(of: "`", with: "")
            .trimmingCharacters(in: .whitespacesAndNewlines)
    }

    /// Preview snippet: second non-empty line (or continuation of first), truncated.
    var preview: String {
        let lines = content.split(separator: "\n", omittingEmptySubsequences: true)
        guard lines.count > 1 else { return "" }
        let line = lines[1].trimmingCharacters(in: .whitespaces)
        return String(line.prefix(120))
    }

    /// Tags excluding virtual tags (e.g. title tags).
    var regularTags: [String] {
        tags.filter { !Self.isTitleTag($0) }
    }

    /// Whether a tag is a virtual title tag (`t:` or `title:` prefix).
    static func isTitleTag(_ tag: String) -> Bool {
        tag.hasPrefix("t:") || tag.hasPrefix("title:")
    }

    /// Extract the value from a title tag, or nil if not a title tag.
    static func titleTagValue(_ tag: String) -> String? {
        for prefix in ["t:", "title:"] {
            if tag.hasPrefix(prefix) {
                return String(tag.dropFirst(prefix.count)).trimmingCharacters(in: .whitespacesAndNewlines)
            }
        }
        return nil
    }

    /// Word count for the note.
    var wordCount: Int {
        content.split(whereSeparator: { $0.isWhitespace || $0.isNewline }).count
    }

    // MARK: - Hashable / Equatable

    func hash(into hasher: inout Hasher) {
        hasher.combine(id)
    }

    static func == (lhs: DecryptedNote, rhs: DecryptedNote) -> Bool {
        // modifiedAt/version proxy for content changes; attachments are
        // compared directly because attachment operations can land within
        // the same millisecond and SwiftUI must still see the change.
        lhs.id == rhs.id && lhs.modifiedAt == rhs.modifiedAt && lhs.version == rhs.version
            && lhs.attachments == rhs.attachments
    }
}
