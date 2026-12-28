import Foundation

/// Merging the drawings of a note that was changed on two devices, so that none is lost.
/// The result is the local text with what the server did to its pages applied to it. The
/// rule is docs/drawing-merge-fixture.json, which the web's `src/lib/utils/drawingMerge.ts`
/// follows too: change them together.
///
/// Labels are compared scalar by scalar, as Swift takes two ways of writing a letter for
/// the same text and the web doesn't. Ids are compared whatever their case.
enum DrawingMerge {

    /// The ids that are drawings.
    enum DrawingIds: Equatable, Sendable {
        /// In a Drawing note, where every page is one.
        case all
        case only(Set<String>)

        fileprivate var test: (String) -> Bool {
            switch self {
            case .all: return { _ in true }
            case .only(let ids):
                let keys = Set(ids.map(DrawingMerge.key))
                return { keys.contains(DrawingMerge.key($0)) }
            }
        }
    }

    /// The ids that are drawings in a note that is not a Drawing note: the attachments of
    /// either side that are named as `drawings`, `others` being the rest. A drawing that
    /// both sides have redrawn is attached to neither, so any page of the ancestor that no
    /// side has attached counts too: otherwise it wouldn't be seen as the page that both
    /// replaced.
    static func drawingIds(ancestor: String?, drawings: [String], others: [String]) -> Set<String> {
        let attached = Set((drawings + others).map(key))
        let pages = DrawingNoteText.read(ancestor ?? "").pages.map(\.attachmentId)
        return Set(drawings).union(pages.filter { !attached.contains(key($0)) })
    }

    /// The local text with the server's changes to pages. Where both sides redrew a page,
    /// both versions are kept, the local one first. The ancestor is nil if it isn't known:
    /// then every page of either side is kept.
    static func text(local: String, server: String, ancestor: String?, drawingIds: DrawingIds) -> String {
        let isDrawing = drawingIds.test
        let localLines = read(local, isDrawing)
        let serverPages = pages(in: server, isDrawing)
        var lines = if let ancestor {
            merge(localLines, serverPages: serverPages, ancestorPages: pages(in: ancestor, isDrawing))
        } else {
            adding(serverPages, to: localLines)
        }
        // The last line has no line break, whichever that now is
        if !lines.isEmpty { lines[lines.count - 1].line.end = "" }
        return DrawingNoteText.joined(lines.map(\.line))
    }

    /// The attachments of the merged note: all but the drawings that were a page of the
    /// side they come from, and that the merged text mentions nowhere, be it among words
    /// or in a code block. A drawing that was attached without a page stays.
    static func attachmentIds(
        merged: String, local: String, server: String,
        localIds: [String], serverIds: [String], drawingIds: DrawingIds
    ) -> [String] {
        let isDrawing = drawingIds.test
        let mentioned = idsMentioned(in: merged)
        let localPages = Set(pages(in: local, isDrawing).map(\.id))
        let serverPages = Set(pages(in: server, isDrawing).map(\.id))
        let attachedLocally = Set(localIds.map(key))
        let attachedOnServer = Set(serverIds.map(key))

        return (localIds + serverIds.filter { !attachedLocally.contains(key($0)) }).filter { id in
            let key = key(id)
            return !isDrawing(id)
                || mentioned.contains(key)
                || (attachedLocally.contains(key) && !localPages.contains(key))
                || (attachedOnServer.contains(key) && !serverPages.contains(key))
        }
    }

    /// Whether the two sides have different drawings, so that merging them is worth offering.
    static func differ(local: String, server: String, drawingIds: DrawingIds) -> Bool {
        let isDrawing = drawingIds.test
        return Set(pages(in: local, isDrawing).map(\.id)) != Set(pages(in: server, isDrawing).map(\.id))
    }

    // MARK: - Reading

    private static func key(_ id: String) -> String { id.lowercased() }

    /// A line that is a page.
    private struct Page {
        /// As it is compared. The line has it as it was written.
        let id: String
        let label: String
        let line: DrawingNoteText.Line
        /// Its place among the pages of its side.
        let position: Int

        func hasLabel(_ other: String) -> Bool {
            label.unicodeScalars.elementsEqual(other.unicodeScalars)
        }
    }

    private struct MergeLine {
        var line: DrawingNoteText.Line
        var page: Page?
        /// In a result: a page that the local side added.
        var isAddition = false
    }

    /// The lines of a text, with the pages that are drawings. An empty text has none.
    private static func read(_ text: String, _ isDrawing: (String) -> Bool) -> [MergeLine] {
        guard !text.isEmpty else { return [] }
        var position = 0
        return DrawingNoteText.lines(of: text.unicodeScalars[...]).map { line in
            guard let page = line.page, isDrawing(page.attachmentId) else { return MergeLine(line: line) }
            defer { position += 1 }
            return MergeLine(
                line: line, page: Page(id: key(page.attachmentId), label: page.label, line: line, position: position)
            )
        }
    }

    private static func pages(in text: String, _ isDrawing: (String) -> Bool) -> [Page] {
        read(text, isDrawing).compactMap(\.page)
    }

    /// The first page with each id.
    private static func byId(_ pages: [Page]) -> [String: Page] {
        Dictionary(pages.map { ($0.id, $0) }, uniquingKeysWith: { first, _ in first })
    }

    /// `attachment:` in lower case and a UUID in either, anywhere in a text.
    private static func idsMentioned(in text: String) -> Set<String> {
        let scheme = Array("attachment:".utf8)
        let idLength = 36
        let bytes = Array(text.utf8)
        var ids = Set<String>()
        var start = 0
        while start + scheme.count + idLength <= bytes.count {
            defer { start += 1 }
            guard bytes[start] == scheme[0], bytes[start...].starts(with: scheme) else { continue }
            let id = bytes[(start + scheme.count)...].prefix(idLength)
            ids.insert(key(String(decoding: id, as: UTF8.self)))
        }
        return ids
    }

    // MARK: - What a side did

    /// What a side did to the pages of the ancestor.
    private struct Changes {
        /// The first page with each id that the side has.
        let pages: [String: Page]
        /// The page that the side put in place of each id that it replaced.
        var replacements: [String: Page] = [:]
        /// The other way round: the id that a page of the side replaced, by its position.
        var replaced: [Int: String] = [:]
    }

    private static func changes(from ancestor: [Page], ids ancestorIds: [String: Page], to side: [Page]) -> Changes {
        var changes = Changes(pages: byId(side))
        var (i, j) = (0, 0)
        for (iEnd, jEnd) in align(ancestor, side) + [(ancestor.count, side.count)] {
            let gone = ancestor[i..<iEnd].filter { changes.pages[$0.id] == nil }
            let added = side[j..<jEnd].filter { ancestorIds[$0.id] == nil }
            for (old, new) in pair(gone, with: added) {
                changes.replaced[new.position] = old.id
                if changes.replacements[old.id] == nil { changes.replacements[old.id] = new }
            }
            (i, j) = (iEnd + 1, jEnd + 1)
        }
        return changes
    }

    /// The pairs of indexes at which two lists of pages match in their longest common
    /// subsequence. Which one is chosen, where several are as long, is part of the rule.
    private static func align(_ a: [Page], _ b: [Page]) -> [(Int, Int)] {
        let width = b.count + 1
        var lengths = [Int32](repeating: 0, count: (a.count + 1) * width)
        for i in a.indices.reversed() {
            for j in b.indices.reversed() {
                lengths[i * width + j] = a[i].id == b[j].id
                    ? lengths[(i + 1) * width + j + 1] + 1
                    : max(lengths[(i + 1) * width + j], lengths[i * width + j + 1])
            }
        }

        var matches: [(Int, Int)] = []
        var (i, j) = (0, 0)
        while i < a.count, j < b.count {
            if a[i].id == b[j].id {
                matches.append((i, j))
                i += 1
                j += 1
            } else if lengths[(i + 1) * width + j] >= lengths[i * width + j + 1] {
                i += 1
            } else {
                j += 1
            }
        }
        return matches
    }

    /// Pages that went, each with the new one in its place: one with the same label, or
    /// else the next.
    private static func pair(_ gone: [Page], with added: [Page]) -> [(old: Page, new: Page)] {
        var left = added
        let sameLabel = gone.map { page in
            left.firstIndex { $0.hasLabel(page.label) }.map { left.remove(at: $0) }
        }
        return zip(gone, sameLabel).compactMap { page, match in
            if let match { return (page, match) }
            return left.isEmpty ? nil : (page, left.removeFirst())
        }
    }

    // MARK: - Merging

    private struct Merged {
        var lines: [MergeLine] = []
        private(set) var ids = Set<String>()

        mutating func add(_ line: MergeLine) {
            lines.append(line)
            if let page = line.page { ids.insert(page.id) }
        }

        /// Put a page of the server in, with the line break of the line above it.
        mutating func putIn(_ page: Page, at index: Int? = nil) {
            let index = index ?? lines.count
            var end = "\n"
            if index > 0 {
                let above = [index - 1, index - 2].filter { $0 >= 0 }.map { lines[$0].line.end }
                end = above.first { !$0.isEmpty } ?? "\n"
                lines[index - 1].line.end = end
            }
            var line = page.line
            line.end = end
            lines.insert(MergeLine(line: line, page: page), at: index)
            ids.insert(page.id)
        }
    }

    /// A local page with another label, or the id of another page. One that has them
    /// already stays to the letter.
    private static func rewritten(_ local: Page, label: String, idFrom other: Page) -> MergeLine {
        guard !local.hasLabel(label) || local.id != other.id else { return MergeLine(line: local.line, page: local) }
        let attachmentId = other.line.page?.attachmentId ?? other.id
        let line = DrawingNoteText.Line(
            text: DrawingNoteText.pageLine(label: label, attachmentId: attachmentId).unicodeScalars[...],
            end: local.line.end,
            page: (label, attachmentId)
        )
        return MergeLine(line: line, page: Page(id: other.id, label: label, line: line, position: local.position))
    }

    private static func merge(
        _ localLines: [MergeLine], serverPages: [Page], ancestorPages: [Page]
    ) -> [MergeLine] {
        let ancestor = byId(ancestorPages)
        let local = changes(from: ancestorPages, ids: ancestor, to: localLines.compactMap(\.page))
        let server = changes(from: ancestorPages, ids: ancestor, to: serverPages)
        var merged = Merged()

        func isNew(_ page: Page) -> Bool {
            local.pages[page.id] == nil && !merged.ids.contains(page.id)
        }

        for line in localLines {
            // Text, or a page that only this side has
            guard let page = line.page, let old = ancestor[local.replaced[page.position] ?? page.id] else {
                merged.add(MergeLine(line: line.line, page: line.page, isAddition: line.page != nil))
                continue
            }

            let theirs = server.pages[old.id] ?? server.replacements[old.id]
            let label = page.hasLabel(old.label) ? theirs?.label ?? page.label : page.label
            if page.id == old.id {
                guard let theirs else { continue }
                if theirs.id == old.id {
                    merged.add(rewritten(page, label: label, idFrom: page))
                } else if isNew(theirs) {
                    merged.add(rewritten(page, label: label, idFrom: theirs))
                }
            } else if let theirs, theirs.id != old.id, theirs.id != page.id {
                merged.add(line)
                if isNew(theirs) { merged.putIn(theirs) }
            } else {
                merged.add(rewritten(page, label: label, idFrom: page))
            }
        }

        for (position, page) in serverPages.enumerated() where ancestor[page.id] == nil && isNew(page) {
            if let old = server.replaced[position], local.pages[old] != nil || local.replacements[old] != nil {
                continue
            }
            // Below the page that the server has before it, or the nearest that is here
            let above = serverPages[..<position].reversed().lazy.compactMap { before -> Int? in
                let id = merged.ids.contains(before.id) ? before.id : local.replacements[before.id]?.id
                return id.flatMap { id in merged.lines.lastIndex { $0.page?.id == id } }
            }.first
            guard var index = above.map({ $0 + 1 }) else {
                merged.putIn(page, at: merged.lines.firstIndex { $0.page != nil })
                continue
            }
            // The local side's new pages come first
            while index < merged.lines.count, merged.lines[index].isAddition { index += 1 }
            merged.putIn(page, at: index)
        }

        // Only an ancestor that has a page twice leaves any
        for page in serverPages where ancestor[page.id] == nil && isNew(page) { merged.putIn(page) }
        return merged.lines
    }

    /// Without an ancestor: the local lines, then the pages that only the server has.
    private static func adding(_ serverPages: [Page], to localLines: [MergeLine]) -> [MergeLine] {
        var merged = Merged()
        for line in localLines { merged.add(line) }
        for page in serverPages where !merged.ids.contains(page.id) { merged.putIn(page) }
        return merged.lines
    }
}
