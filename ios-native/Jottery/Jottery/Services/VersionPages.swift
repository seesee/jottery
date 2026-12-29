import Foundation

/// What the version browser shows of an old version: the pages of a Drawing note, with
/// those that changed marked, and the pictures that a Markdown version needs. The web's
/// `src/lib/utils/versionPages.ts`; both are held to docs/drawing-version-fixture.json.
struct VersionPages: Equatable {

    struct Page: Equatable {
        let label: String
        /// As the version has it, so compare it whatever its case.
        let attachmentId: String
        let isChanged: Bool
    }

    let pages: [Page]
    let changedCount: Int
    /// The pages of the version before that this one lacks.
    let removedCount: Int

    /// `before` is the content of the entry shown next below in the list, or nil for the
    /// oldest, which marks nothing.
    init(text: String, before: String?) {
        let lines = DrawingNoteText.read(text).pages
        let now = Set(lines.map { $0.attachmentId.lowercased() })
        let earlier = before.map { Set(DrawingNoteText.read($0).pages.map { $0.attachmentId.lowercased() }) }

        pages = lines.map { line in
            Page(
                label: line.label, attachmentId: line.attachmentId,
                isChanged: earlier.map { !$0.contains(line.attachmentId.lowercased()) } ?? false
            )
        }
        changedCount = pages.count { $0.isChanged }
        removedCount = earlier?.subtracting(now).count ?? 0
    }

    // MARK: - Markdown

    /// The attachment ids that a Markdown text draws as pictures: `![…](attachment:<id>)`,
    /// in order, once each, as written first. Nothing in a code block is drawn. A
    /// reference by filename names no id, and the preview doesn't follow one.
    static func picturedIds(inMarkdown text: String) -> [String] {
        var seen = Set<String>()
        return picturedSpellings(inMarkdown: text).filter { seen.insert($0.lowercased()).inserted }
    }

    /// The same, with an id once for every way its letters' case is written. The preview
    /// finds a file only under the very letters that the text has.
    static func picturedSpellings(inMarkdown text: String) -> [String] {
        // Reading Markdown is slow, and most notes have no pictures
        guard text.range(of: "attachment:", options: .caseInsensitive) != nil else { return [] }
        // Foundation forgets a picture that is inside a link, so no other link is left whole
        let unlinked = text.replacingOccurrences(
            of: #"\]\((?!\s*<?attachment:)"#, with: "] (", options: [.regularExpression, .caseInsensitive]
        )
        guard let parsed = try? AttributedString(
            markdown: unlinked,
            options: .init(interpretedSyntax: .full, failurePolicy: .returnPartiallyParsedIfPossible)
        ) else { return [] }

        var seen = Set<String>()
        return parsed.runs.compactMap { run in
            run.imageURL.flatMap { attachmentId(in: $0.absoluteString) }
        }.filter { seen.insert($0).inserted }
    }

    /// The id a URL names: in full, or without its hyphens and with anything after it,
    /// such as ".png".
    private static func attachmentId(in url: String) -> String? {
        let scheme = "attachment:"
        guard url.lowercased().hasPrefix(scheme) else { return nil }
        let reference = String(url.dropFirst(scheme.count))
        if reference.count == 36, UUID(uuidString: reference) != nil { return reference }

        let digits = Array(reference.prefix(32))
        guard digits.count == 32, digits.allSatisfy({ $0.isASCII && $0.isHexDigit }) else { return nil }
        return [0..<8, 8..<12, 12..<16, 16..<20, 20..<32].map { String(digits[$0]) }.joined(separator: "-")
    }
}
