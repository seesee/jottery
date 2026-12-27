import Foundation

/// Where a drawing's image goes in a note's text, by the rules of the web's
/// `drawingFlow.ts` and `attachmentSwaps.ts`.
enum DrawingText {

    /// Put Markdown at a place in a text that may have been changed since.
    /// `offset` counts UTF-16 units in `opened`, the text at the time. With no
    /// place, or none that can still be found, it goes at the end.
    static func inserting(_ markdown: String, at offset: Int?, of opened: String, in text: String) -> String {
        if let offset, let place = index(at: offset, in: opened) {
            let before = opened[..<place]
            let after = opened[place...]
            if text == opened { return before + markdown + after }
            if !before.isEmpty, text.hasPrefix(before) { return before + markdown + text.dropFirst(before.count) }
            if !after.isEmpty, text.hasSuffix(after) { return text.dropLast(after.count) + markdown + after }
        }
        return text.contains { !$0.isWhitespace } ? "\(text)\n\n\(markdown)" : markdown
    }

    private static func index(at offset: Int, in text: String) -> String.Index? {
        guard offset >= 0, offset <= text.utf16.count else { return nil }
        // Not between the halves of an emoji
        return String.Index(utf16Offset: offset, in: text).samePosition(in: text)
    }

    /// Put Markdown on a line of its own, below the first one that shows an
    /// attachment, or at the end.
    static func inserting(_ markdown: String, below attachmentId: String, in text: String) -> String {
        var place = text.endIndex
        if let shown = text.range(of: "attachment:\(attachmentId)"),
           let lineEnd = text.unicodeScalars[shown.upperBound...].firstIndex(of: "\n") {
            place = lineEnd
        }
        return "\(text[..<place])\(text.isEmpty ? "" : "\n")\(markdown)\(text[place...])"
    }

    /// A text without an attachment's image, nor its line if there was nothing else on it.
    static func removingImage(of attachmentId: String, from text: String) -> String {
        let id = NSRegularExpression.escapedPattern(for: attachmentId)
        let image = #"!\[(?:\\.|[^\\\]])*\]\(attachment:"# + id + #"\)"#
        return [#"^[ \t]*"# + image + #"[ \t]*\n|\n[ \t]*"# + image + #"[ \t]*$"#, image].reduce(text) { text, pattern in
            guard let expression = try? NSRegularExpression(pattern: pattern, options: .anchorsMatchLines) else { return text }
            return expression.stringByReplacingMatches(
                in: text, range: NSRange(text.startIndex..., in: text), withTemplate: ""
            )
        }
    }

    /// The attachment put in place of another, as saving a drawing does. The new one
    /// is at the old one's place in the list, and in the text. Nil if none was.
    static func successor(
        of attachmentId: String, listedIn before: [AttachmentRef], now after: [AttachmentRef], content: String
    ) -> AttachmentRef? {
        let wasThere = Set(before.map(\.id))
        let isThere = Set(after.map(\.id))
        func isShown(_ ref: AttachmentRef) -> Bool { content.contains("attachment:\(ref.id)") }

        // Those in both lists divide each into runs. Two runs match if they are as long.
        func runs(_ list: [AttachmentRef], _ isInBoth: (String) -> Bool) -> [[AttachmentRef]] {
            list.reduce(into: [[]]) { found, ref in
                if isInBoth(ref.id) { found.append([]) } else { found[found.count - 1].append(ref) }
            }
        }
        let gone = runs(before, isThere.contains)
        let added = runs(after, wasThere.contains)

        for (index, run) in gone.enumerated() {
            guard let position = run.firstIndex(where: { $0.id == attachmentId }) else { continue }
            let candidates = added.indices.contains(index) ? added[index] : []
            // At the end of the list, more may have been added since
            let isLast = index == gone.count - 1
            guard isLast ? candidates.count >= run.count : candidates.count == run.count else { return nil }
            let (old, new) = (run[position], candidates[position])
            return old.mimeType == new.mimeType && isShown(new) && !isShown(old) ? new : nil
        }
        return nil
    }
}
