import Foundation
import Testing

@testable import Jottery

/// docs/drawing-note-fixture.json, which web runs too: what either client writes in a
/// Drawing note, the other has to read, and neither may touch the text between pages.
enum DrawingNoteFixture {
    struct File: Decodable {
        let read: [Read]
        let edit: [Edit]
        let line: [Line]
    }

    struct Read: Decodable, Sendable, CustomTestStringConvertible {
        struct Page: Decodable, Sendable {
            let label: String
            let attachmentId: String
        }
        let name: String
        let content: String
        let pages: [Page]
        let isOnlyPages: Bool
        var testDescription: String { name }
    }

    struct Edit: Decodable, Sendable, CustomTestStringConvertible {
        enum Operation: String, Decodable { case append, remove, move, rename }
        struct Arguments: Decodable, Sendable {
            let attachmentId: String
            let label: String?
            let toIndex: Int?
        }
        let name: String
        let content: String
        let op: Operation
        let args: Arguments
        let expected: String
        var testDescription: String { name }
    }

    struct Line: Decodable, Sendable, CustomTestStringConvertible {
        let name: String
        let label: String
        let attachmentId: String
        let expected: String
        var testDescription: String { name }
    }

    static let file: File? = {
        // Up from this file to the repository root, which the simulator can read.
        let root = URL(fileURLWithPath: #filePath)
            .deletingLastPathComponent().deletingLastPathComponent()
            .deletingLastPathComponent().deletingLastPathComponent()
        let url = root.appendingPathComponent("docs/drawing-note-fixture.json")
        return (try? Data(contentsOf: url)).flatMap { try? JSONDecoder().decode(File.self, from: $0) }
    }()
}

struct DrawingNoteFixtureTests {

    /// Swift takes two ways of writing a letter for the same text, and the other
    /// clients don't.
    private func isExactly(_ text: String, _ expected: String) -> Bool {
        text.unicodeScalars.elementsEqual(expected.unicodeScalars)
    }

    /// Guards the tests below, which would pass with no cases.
    @Test func theFixtureIsLoaded() throws {
        let file = try #require(DrawingNoteFixture.file)
        #expect(file.read.count >= 50)
        #expect(file.edit.count >= 35)
        #expect(file.line.count >= 10)
    }

    @Test(arguments: DrawingNoteFixture.file?.read ?? [])
    func thePagesAreWhatTheFixtureSays(_ fixture: DrawingNoteFixture.Read) {
        let (pages, hasOtherText) = DrawingNoteText.read(fixture.content)

        #expect(pages.count == fixture.pages.count)
        for (page, expected) in zip(pages, fixture.pages) {
            #expect(isExactly(page.label, expected.label))
            #expect(page.attachmentId == expected.attachmentId)
        }
        #expect(DrawingNoteText.isOnlyPages(fixture.content) == fixture.isOnlyPages)
        #expect(hasOtherText == !fixture.isOnlyPages)
    }

    /// The first page names the note.
    @Test(arguments: DrawingNoteFixture.file?.read ?? [])
    func aPagesLabelIsTheTitleItsLineGives(_ fixture: DrawingNoteFixture.Read) {
        let lines = fixture.content.unicodeScalars.split(separator: "\n", omittingEmptySubsequences: false)
        for page in DrawingNoteText.read(fixture.content).pages {
            let title = DecryptedNote.linkTitle(content: String(lines[page.line]), tags: [])
            #expect(isExactly(title, page.label.trimmingCharacters(in: .whitespaces)))
        }
    }

    @Test(arguments: DrawingNoteFixture.file?.edit ?? [])
    func aChangeGivesTheTextTheFixtureSays(_ fixture: DrawingNoteFixture.Edit) throws {
        let (content, id) = (fixture.content, fixture.args.attachmentId)
        let result = switch fixture.op {
        case .append:
            DrawingNoteText.appending(content, label: try #require(fixture.args.label), attachmentId: id)
        case .remove:
            DrawingNoteText.removing(content, attachmentId: id)
        case .move:
            DrawingNoteText.moving(content, attachmentId: id, toIndex: try #require(fixture.args.toIndex))
        case .rename:
            DrawingNoteText.renaming(content, attachmentId: id, label: try #require(fixture.args.label))
        }
        #expect(isExactly(result, fixture.expected), "gave \(result.debugDescription)")
    }

    @Test(arguments: DrawingNoteFixture.file?.line ?? [])
    func aLineIsWrittenAsTheFixtureSays(_ fixture: DrawingNoteFixture.Line) {
        let line = DrawingNoteText.pageLine(label: fixture.label, attachmentId: fixture.attachmentId)
        #expect(isExactly(line, fixture.expected), "gave \(line.debugDescription)")
    }

    // MARK: - The note list

    private static let id = "6f1e0a52-3c1d-4b6e-9a70-0c5d2f7b8e11"

    /// As web's `drawingSummary`.
    @Test func theSummaryHasThePagesAndTheStartOfOtherText() {
        let page = DrawingNoteText.pageLine(label: "One", attachmentId: Self.id)
        let content = "\(page)\n  some text \n\(page)\nmore"
        #expect(DrawingNoteText.summary(content, length: 100) == (2, "some text more"))
        #expect(DrawingNoteText.summary(content, length: 7) == (2, "some te"))
        #expect(DrawingNoteText.summary("", length: 100) == (0, ""))
    }

    /// The list asks for every row, so a huge note isn't read to its end.
    @Test func theSummaryReadsNoMoreThanTheStartOfAHugeNote() {
        let page = DrawingNoteText.pageLine(label: "One", attachmentId: Self.id)
        let filler = String(repeating: String(repeating: "x", count: 99) + "\n", count: 5_000)
        #expect(DrawingNoteText.summary("\(page)\n\(filler)\(page)", length: 10) == (1, "xxxxxxxxxx"))

        let thousand = Array(repeating: page, count: 1_000).joined(separator: "\n")
        #expect(DrawingNoteText.summary(thousand, length: 100).pages == 1_000)
    }
}
