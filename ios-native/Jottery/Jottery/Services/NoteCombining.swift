import Foundation

/// The rules for combining notes, which are the web client's `combineNotes`.
/// `NoteRepository.combine` applies them.
enum NoteCombining {

    enum Failure: Error, Equatable {
        /// It takes two notes that can still be changed.
        case tooFewNotes
        /// A file hasn't reached this device, so it can't be copied.
        case attachmentNotOnDevice
    }

    static let separator = "\n\n---\n\n"

    /// The notes that can be combined, oldest first. Locked and archived notes
    /// are read-only, so they aren't taken apart and put in the bin.
    static func combinable(_ notes: [DecryptedNote]) -> [DecryptedNote] {
        notes
            .filter { !$0.locked && !$0.archived && !$0.deleted }
            .sorted { ($0.createdAt, $0.id) < ($1.createdAt, $1.id) }
    }

    static func content(of notes: [DecryptedNote]) -> String {
        notes.map(\.content).joined(separator: separator)
    }

    /// Every tag once in the order they're met, or only the oldest note's.
    static func tags(of notes: [DecryptedNote], merging: Bool) -> [String] {
        guard merging else { return notes.first?.tags ?? [] }
        var seen = Set<String>()
        return notes.flatMap(\.tags).filter { seen.insert($0).inserted }
    }

    /// `content` with its attachment references moved to the copies, given by old
    /// id. The same rule as the web's `rewriteAttachmentReferences`: only the
    /// target of a link, image or `[label]:` definition is a reference, and it's
    /// the id itself, or the id without hyphens and then anything, such as ".png".
    /// It keeps the form it was written in.
    ///
    /// The text may come from a file, so this goes through it once, however many
    /// ids there are.
    static func content(_ content: String, followingCopies newIds: [String: String]) -> String {
        guard !newIds.isEmpty else { return content }
        let unhyphenated = Dictionary(
            newIds.map { ($0.key.replacingOccurrences(of: "-", with: ""), $0.value.replacingOccurrences(of: "-", with: "")) },
            uniquingKeysWith: { first, _ in first }
        )
        func moved(_ reference: ArraySlice<Unicode.Scalar>) -> String? {
            if let new = newIds[string(reference)] { return new }
            guard let new = unhyphenated[string(reference.prefix(unhyphenatedLength))] else { return nil }
            return new + string(reference.dropFirst(unhyphenatedLength))
        }

        let text = Array(content.unicodeScalars)
        var result = String.UnicodeScalarView()
        var copied = 0
        var position = 0
        while position < text.count {
            guard let target = attachmentTarget(in: text, at: position) else {
                position += 1
                continue
            }
            if let new = moved(text[target]) {
                result.append(contentsOf: text[copied..<target.lowerBound])
                result.append(contentsOf: new.unicodeScalars)
                copied = target.upperBound
            }
            position = target.upperBound
        }
        result.append(contentsOf: text[copied...])
        return String(result)
    }

    // MARK: - Attachment references

    /// Whether any of these ids is somewhere in `content`, with its hyphens or
    /// without. If not, `content(_:followingCopies:)` would change nothing. A plain
    /// search of the bytes, much quicker than looking for references, but once
    /// per id: for the few ids of an editing session.
    static func mayName(_ ids: some Sequence<String>, in content: String) -> Bool {
        var content = content
        return content.withUTF8 { text in
            guard let start = text.baseAddress, !text.isEmpty else { return false }
            return ids.contains { id in
                [id, id.replacingOccurrences(of: "-", with: "")].contains { form in
                    let bytes = Array(form.utf8)
                    return memmem(start, text.count, bytes, bytes.count) != nil
                }
            }
        }
    }

    /// A UUID's length without its hyphens.
    private static let unhyphenatedLength = 32
    private static let scheme = Array("attachment:".unicodeScalars)

    private static func string(_ scalars: ArraySlice<Unicode.Scalar>) -> String {
        String(String.UnicodeScalarView(scalars))
    }

    /// What follows `attachment:` in a link target or definition that starts at
    /// `start`, or nil if none does.
    private static func attachmentTarget(in text: [Unicode.Scalar], at start: Int) -> Range<Int>? {
        var position: Int
        if text[start] == "]", start + 1 < text.count, text[start + 1] == "(" {
            position = skip(in: text, from: start + 2) { $0.properties.isWhitespace }
        } else if start == 0 || text[start - 1] == "\n", let end = definitionLabelEnd(in: text, from: start) {
            position = skip(in: text, from: end) { $0 == " " || $0 == "\t" }
        } else {
            return nil
        }
        if position < text.count, text[position] == "<" { position += 1 }
        guard text[position...].starts(with: scheme) else { return nil }
        position += scheme.count
        let end = skip(in: text, from: position) { !$0.properties.isWhitespace && !"<>()\"'".unicodeScalars.contains($0) }
        return end > position ? position..<end : nil
    }

    /// Where the `[label]:` that starts a line ends, if there is one. It may be
    /// indented or in a quote, and a backslash escapes a bracket in the label.
    private static func definitionLabelEnd(in text: [Unicode.Scalar], from lineStart: Int) -> Int? {
        let open = skip(in: text, from: lineStart) { $0 == " " || $0 == "\t" || $0 == ">" }
        guard open < text.count, text[open] == "[" else { return nil }
        var position = open + 1
        while position < text.count, text[position] != "]", text[position] != "\n" {
            position += text[position] == "\\" && position + 1 < text.count && text[position + 1] != "\n" ? 2 : 1
        }
        guard position > open + 1, position + 1 < text.count,
              text[position] == "]", text[position + 1] == ":" else { return nil }
        return position + 2
    }

    private static func skip(in text: [Unicode.Scalar], from start: Int, while matches: (Unicode.Scalar) -> Bool) -> Int {
        var position = start
        while position < text.count, matches(text[position]) { position += 1 }
        return position
    }
}
