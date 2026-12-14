import Foundation
import Testing

@testable import Jottery

/// docs/note-title-fixture.json, which every client runs, so that a wiki link,
/// the alphabetical sort and the note list name a note the same way everywhere
/// (parity-02).
enum NoteTitleFixture {
    struct File: Decodable {
        let cases: [Case]
    }

    struct Case: Decodable, Sendable, CustomTestStringConvertible {
        let name: String
        let content: String
        let tags: [String]
        let expected: String
        var testDescription: String { name }
    }

    static let file: File? = {
        // Up from this file to the repository root, which the simulator can read.
        let root = URL(fileURLWithPath: #filePath)
            .deletingLastPathComponent().deletingLastPathComponent()
            .deletingLastPathComponent().deletingLastPathComponent()
        let url = root.appendingPathComponent("docs/note-title-fixture.json")
        return (try? Data(contentsOf: url)).flatMap { try? JSONDecoder().decode(File.self, from: $0) }
    }()

    static var cases: [Case] { file?.cases ?? [] }
}

struct NoteTitleFixtureTests {

    private func note(_ content: String, tags: [String] = []) -> DecryptedNote {
        DecryptedNote(
            id: UUID().uuidString, createdAt: Date(), modifiedAt: Date(), syncedAt: nil, content: content, tags: tags,
            attachments: [], pinned: false, archived: false, archivedAt: nil, locked: false,
            lockedAt: nil, deleted: false, deletedAt: nil, version: 1, wordWrap: true, syntaxLanguage: "plain",
            showPreview: false, color: nil, contentHash: nil, parentHash: nil, hashChain: [], needsSync: false,
            decryptedAt: Date()
        )
    }

    /// Guards the parameterised test below, which would pass with no cases.
    @Test func theFixtureIsLoaded() {
        #expect(NoteTitleFixture.cases.count >= 39)
    }

    @Test(arguments: NoteTitleFixture.cases)
    func theTitleIsWhatTheFixtureSays(_ fixture: NoteTitleFixture.Case) {
        #expect(note(fixture.content, tags: fixture.tags).linkTitle == fixture.expected)
    }

    /// What the list shows: the same title, cut to 80 characters, or the
    /// placeholder when there is none.
    @Test(arguments: NoteTitleFixture.cases)
    func theDisplayedTitleIsTheSameTitleShortened(_ fixture: NoteTitleFixture.Case) {
        let shown = note(fixture.content, tags: fixture.tags).title
        #expect(shown == (fixture.expected.isEmpty ? L.noteUntitled : String(fixture.expected.prefix(80))))
    }

    @Test func theAlphabeticalSortGoesByTheWholeTitle() {
        let bold = note("**Banana**")
        let heading = note("# Apple")
        let plain = note("Cherry")

        let sorted = SearchService.sort(notes: [plain, bold, heading], order: .alpha)

        #expect(sorted.map(\.id) == [heading.id, bold.id, plain.id])
    }

    /// Two notes the same for their first 80 characters still sort by the rest.
    @Test func aLongTitleSortsPastItsEightiethCharacter() {
        let stem = String(repeating: "a", count: 80)
        let later = note(stem + "z")
        let earlier = note(stem + "b")

        let sorted = SearchService.sort(notes: [later, earlier], order: .alpha)

        #expect(sorted.map(\.id) == [earlier.id, later.id])
    }
}
