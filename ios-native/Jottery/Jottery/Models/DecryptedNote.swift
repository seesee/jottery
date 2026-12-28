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
    /// non-empty line without its markdown, or the label of a picture or
    /// attachment reference that is all there is on that line. Wiki links and
    /// the alphabetical sort go by this, whole. Empty when the note has no title.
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
        // Read by Unicode scalar, as the other clients do: a combining mark
        // doesn't hide a bracket or a marker. Lines end at a line feed; a
        // carriage return before it is whitespace.
        var rest = content.unicodeScalars[...]
        while !rest.isEmpty {
            let lineEnd = rest.firstIndex(of: "\n") ?? rest.endIndex
            let line = trimmedForTitle(rest[..<lineEnd])
            rest = lineEnd == rest.endIndex ? rest[lineEnd...] : rest[rest.index(after: lineEnd)...]
            if line.isEmpty { continue }
            if let label = referenceLabel(line) {
                // A reference with an empty label counts as an empty line.
                if label.isEmpty { continue }
                return label
            }
            let markers: Set<Unicode.Scalar> = ["*", "_", "`"]
            let kept = String.UnicodeScalarView(line.drop { $0 == "#" }.filter { !markers.contains($0) })
            return String(trimmedForTitle(kept[...]))
        }
        return ""
    }

    /// Trims whitespace as the title rule has it, which is JavaScript's: a byte
    /// order mark is whitespace, U+0085 and a zero width space aren't.
    static func trimmedForTitle(_ text: Substring.UnicodeScalarView) -> Substring.UnicodeScalarView {
        func isSpace(_ scalar: Unicode.Scalar) -> Bool {
            scalar == "\u{FEFF}" || (scalar.properties.isWhitespace && scalar != "\u{85}")
        }
        let start = text.drop(while: isSpace)
        guard let last = start.lastIndex(where: { !isSpace($0) }) else { return start }
        return start[...last]
    }

    /// The label of a line that is exactly one `![label](target)` or
    /// `[label](attachment:…)`, trimmed, or nil for any other line. The grammar
    /// is in docs/note-title-fixture.json.
    private static func referenceLabel(_ line: Substring.UnicodeScalarView) -> String? {
        let isImage = line.starts(with: "![".unicodeScalars)
        guard isImage || line.first == "[", line.last == ")" else { return nil }

        let scalars = Array(line)
        let last = scalars.count - 1
        guard let read = readLabel(scalars, from: isImage ? 2 : 1), scalars[read.end + 1] == "(" else { return nil }

        let target = read.end + 2
        guard isImage || scalars[target...].starts(with: "attachment:".unicodeScalars) else { return nil }

        // The last bracket closes the target, unless something closed it earlier.
        var depth = 1
        var index = target
        while index <= last {
            switch scalars[index] {
            case "\\":
                index += 1
            case "(":
                depth += 1
            case ")":
                if index == last { return String(trimmedForTitle(read.label.unicodeScalars[...])) }
                depth -= 1
                if depth == 0 { return nil }
            default:
                break
            }
            index += 1
        }
        return nil
    }

    /// The label that starts at `start`, with `\[`, `\]` and `\\` unescaped, and the
    /// place of the bracket that closes it. Nil if there's none, or a bracket in it
    /// that isn't escaped.
    static func readLabel(_ scalars: [Unicode.Scalar], from start: Int) -> (label: String, end: Int)? {
        let escapable: Set<Unicode.Scalar> = ["[", "]", "\\"]
        var label = String.UnicodeScalarView()
        var index = start
        while index < scalars.count, scalars[index] != "]" {
            if scalars[index] == "[" { return nil }
            if scalars[index] == "\\", index + 1 < scalars.count {
                if !escapable.contains(scalars[index + 1]) { label.append("\\") }
                index += 1
            }
            label.append(scalars[index])
            index += 1
        }
        return index < scalars.count ? (String(label), index) : nil
    }

    /// Preview snippet: second non-empty line (or continuation of first), truncated.
    /// Of a drawing, how many pages it has, and any other text.
    var preview: String {
        if syntaxLanguage == NoteType.drawing {
            let (pages, text) = DrawingNoteText.summary(content, length: 120)
            let count = pages == 0 ? L.drawingNoPages : L.drawingPageCount(pages)
            return text.isEmpty ? count : "\(count) · \(text)"
        }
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
        titleTagValue(tag) != nil
    }

    /// Extract the value from a title tag, or nil if not a title tag.
    /// Read by Unicode scalar: `hasPrefix` would miss a colon that a combining
    /// mark follows.
    static func titleTagValue(_ tag: String) -> String? {
        for prefix in ["t:", "title:"] {
            if tag.unicodeScalars.starts(with: prefix.unicodeScalars) {
                return String(trimmedForTitle(tag.unicodeScalars.dropFirst(prefix.unicodeScalars.count)))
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
