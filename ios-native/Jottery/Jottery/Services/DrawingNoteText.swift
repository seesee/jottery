import Foundation

/// A line of a Drawing note that stands for a page.
struct DrawingPageLine: Equatable {
    /// Counted from 0.
    let line: Int
    let label: String
    /// As the note has it, so compare it whatever its case.
    let attachmentId: String
}

/// The content of a Drawing note: one line for each page, which is an image reference
/// to the page's attachment. Lines that are anything else are kept as they are, and
/// where they are. The web's `src/lib/utils/drawingNote.ts`; both are held to
/// docs/drawing-note-fixture.json.
///
/// Read by Unicode scalar, as the other clients do: Swift takes a Windows line ending,
/// or a bracket and the combining mark after it, for one character.
enum DrawingNoteText {

    typealias Scalars = Substring.UnicodeScalarView

    struct Line {
        var text: Scalars
        /// The line break after it, if any.
        var end: String
        /// The page that it stands for, if any.
        var page: (label: String, attachmentId: String)?

        func isPage(_ attachmentId: String) -> Bool {
            page?.attachmentId.lowercased() == attachmentId.lowercased()
        }
    }

    // MARK: - Reading

    static func read(_ content: String) -> (pages: [DrawingPageLine], hasOtherText: Bool) {
        read(lines(of: content.unicodeScalars[...]))
    }

    private static func read(_ lines: [Line]) -> (pages: [DrawingPageLine], hasOtherText: Bool) {
        let pages = lines.enumerated().compactMap { index, line in
            line.page.map { DrawingPageLine(line: index, label: $0.label, attachmentId: $0.attachmentId) }
        }
        return (pages, lines.contains(where: isOtherText))
    }

    private static func isOtherText(_ line: Line) -> Bool {
        line.page == nil && !isBlank(line)
    }

    private static func isBlank(_ line: Line) -> Bool {
        DecryptedNote.trimmedForTitle(line.text).isEmpty
    }

    /// Whether a note can become a Drawing note without text that its pages wouldn't show.
    static func isOnlyPages(_ content: String) -> Bool {
        !read(content).hasOtherText
    }

    /// Text of a drawing that is read for its summary: some thousand pages of it.
    private static let summaryReads = 200_000

    /// The number of pages and the start of any other text, for the note list. That
    /// asks for every drawing, so of a huge one only the start is read.
    static func summary(_ content: String, length: Int) -> (pages: Int, text: String) {
        var start = content.unicodeScalars.prefix(summaryReads)
        // Not a line that was cut, unless there is no other
        if start.endIndex < content.unicodeScalars.endIndex, let lineEnd = start.lastIndex(of: "\n") {
            start = start[...lineEnd]
        }

        let lines = lines(of: start)
        var text = ""
        for line in lines where isOtherText(line) {
            guard text.count < length else { break }
            text += (text.isEmpty ? "" : " ") + String(DecryptedNote.trimmedForTitle(line.text))
        }
        return (lines.count { $0.page != nil }, String(text.prefix(length)))
    }

    /// Every line, a page or not. An empty text has one, which is empty.
    static func lines(of content: Scalars) -> [Line] {
        let parts = content.split(separator: "\n", omittingEmptySubsequences: false)
        var lines = parts.enumerated().map { index, part in
            if index == parts.count - 1 { return Line(text: part, end: "", page: page(on: part)) }
            let text = part.last == "\r" ? part.dropLast() : part
            return Line(text: text, end: part.last == "\r" ? "\r\n" : "\n", page: page(on: text))
        }

        // A code block is text. One that never ends isn't one, or no page could be
        // added below it.
        var start: Int?
        for index in lines.indices {
            let fence = fence(on: lines[index].text)
            if let opened = start {
                guard fence == .bare else { continue }
                for inside in opened..<index { lines[inside].page = nil }
                start = nil
            } else if fence != nil {
                start = index
            }
        }
        return lines
    }

    private enum Fence {
        /// Nothing but backticks, so it can end a block, too.
        case bare
        case withInfo
    }

    private static func fence(on line: Scalars) -> Fence? {
        let text = DecryptedNote.trimmedForTitle(line)
        let after = text.drop { $0 == "`" }
        guard text.starts(with: "```".unicodeScalars), !after.contains("`") else { return nil }
        return after.isEmpty ? .bare : .withInfo
    }

    private static let referenceStart = "![".unicodeScalars
    private static let referenceEnd = "](attachment:".unicodeScalars
    /// Where the hyphens are in a UUID, and how long it is.
    private static let hyphens: Set<Int> = [8, 13, 18, 23]
    private static let idLength = 36

    /// The page that a line stands for. Its label is read as the title rule reads it,
    /// so that the first page's label is the note's title.
    private static func page(on text: Scalars) -> (label: String, attachmentId: String)? {
        let line = DecryptedNote.trimmedForTitle(text)
        // Most of a line can be megabytes of something else, so its ends are looked at first
        guard line.starts(with: referenceStart), line.last == ")" else { return nil }
        let end = line.suffix(referenceEnd.count + idLength + 1)
        guard end.starts(with: referenceEnd) else { return nil }
        let id = end.dropFirst(referenceEnd.count).dropLast()
        guard id.count == idLength, id.enumerated().allSatisfy({ index, scalar in
            hyphens.contains(index) ? scalar == "-" : scalar.isASCII && scalar.properties.isASCIIHexDigit
        }) else { return nil }

        let scalars = Array(line)
        guard let read = DecryptedNote.readLabel(scalars, from: referenceStart.count),
              read.end == scalars.count - end.count else { return nil }
        return (read.label, String(id))
    }

    // MARK: - Writing

    static func joined(_ lines: [Line]) -> String {
        var content = String.UnicodeScalarView()
        for line in lines {
            content.append(contentsOf: line.text)
            content.append(contentsOf: line.end.unicodeScalars)
        }
        return String(content)
    }

    static func pageLine(label: String, attachmentId: String) -> String {
        var line = "![".unicodeScalars
        var isAfterBreak = false
        for scalar in label.unicodeScalars {
            let isBreak = scalar == "\r" || scalar == "\n"
            defer { isAfterBreak = isBreak }
            if isBreak {
                if !isAfterBreak { line.append(" ") }
                continue
            }
            if scalar == "[" || scalar == "]" || scalar == "\\" { line.append("\\") }
            line.append(scalar)
        }
        line.append(contentsOf: "](attachment:\(attachmentId))".unicodeScalars)
        return String(line)
    }

    /// Add a page as the last line, in place of any blank lines at the end.
    static func appending(_ content: String, label: String, attachmentId: String) -> String {
        var lines = lines(of: content.unicodeScalars[...])
        let lineEnding = lines.contains { $0.end == "\r\n" } ? "\r\n" : "\n"
        while let last = lines.last, isBlank(last) { lines.removeLast() }
        if !lines.isEmpty { lines[lines.count - 1].end = lineEnding }
        return joined(lines) + pageLine(label: label, attachmentId: attachmentId)
    }

    /// Take a page out: every line of it, as its attachment goes too.
    static func removing(_ content: String, attachmentId: String) -> String {
        let lines = lines(of: content.unicodeScalars[...])
        var kept = lines.filter { !$0.isPage(attachmentId) }
        guard kept.count < lines.count else { return content }
        // The last line has no line break, whichever that now is
        if !kept.isEmpty { kept[kept.count - 1].end = "" }
        return joined(kept)
    }

    /// Put a page at an index among the pages. They change places with each other only,
    /// so all other text stays on its line. Of a page that is there twice, the first moves.
    static func moving(_ content: String, attachmentId: String, toIndex: Int) -> String {
        var lines = lines(of: content.unicodeScalars[...])
        let places = lines.indices.filter { lines[$0].page != nil }
        guard let from = places.firstIndex(where: { lines[$0].isPage(attachmentId) }) else { return content }

        var texts = places.map { lines[$0].text }
        let moved = texts.remove(at: from)
        texts.insert(moved, at: min(max(0, toIndex), texts.count))
        for (place, text) in zip(places, texts) { lines[place].text = text }
        return joined(lines)
    }

    /// Change a page's label, on every line of it, and nothing round it.
    static func renaming(_ content: String, attachmentId: String, label: String) -> String {
        joined(lines(of: content.unicodeScalars[...]).map { line in
            guard let page = line.page, line.isPage(attachmentId) else { return line }
            let shown = DecryptedNote.trimmedForTitle(line.text)
            var text = String.UnicodeScalarView(line.text[..<shown.startIndex])
            text.append(contentsOf: pageLine(label: label, attachmentId: page.attachmentId).unicodeScalars)
            text.append(contentsOf: line.text[shown.endIndex...])
            return Line(text: text[...], end: line.end, page: page)
        })
    }
}
