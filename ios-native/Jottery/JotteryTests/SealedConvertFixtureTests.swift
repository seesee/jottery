import CryptoKit
import Foundation
import Testing

@testable import Jottery

/// docs/sealed-convert-fixture.json, run by web and the TUI too. Any client can move an account,
/// and each of the others then reads what it wrote, so the bodies have to be the same to the byte.
enum SealedConvertFixture {
    struct File: Decodable {
        let syncKey: Data
        let cases: [Case]
        let dates: [DateCase]
    }

    struct Case: Decodable, Sendable, CustomTestStringConvertible {
        enum Item: Sendable {
            case note(OpenedNote), version(OpenedVersion), search(OpenedSearch), deletion(OpenedDeletion)
        }

        let name, kind: String
        let item: Item
        let body, cannotConvert: String?
        var testDescription: String { name }

        private enum CodingKeys: String, CodingKey { case name, kind, item, body, cannotConvert }

        init(from decoder: Decoder) throws {
            let fields = try decoder.container(keyedBy: CodingKeys.self)
            name = try fields.decode(String.self, forKey: .name)
            kind = try fields.decode(String.self, forKey: .kind)
            body = try fields.decodeIfPresent(String.self, forKey: .body)
            cannotConvert = try fields.decodeIfPresent(String.self, forKey: .cannotConvert)
            item = switch kind {
            case "note": .note(try fields.decode(OpenedNote.self, forKey: .item))
            case "version": .version(try fields.decode(OpenedVersion.self, forKey: .item))
            case "search": .search(try fields.decode(OpenedSearch.self, forKey: .item))
            case "deletion": .deletion(try fields.decode(OpenedDeletion.self, forKey: .item))
            default: throw DecodingError.dataCorruptedError(forKey: .kind, in: fields, debugDescription: "no such kind")
            }
        }

        func convert(with items: SealedItems) throws -> SealedBody {
            switch item {
            case .note(let note): .note(try SealedConvert.convertNote(note, with: items))
            case .version(let version): .version(try SealedConvert.convertVersion(version, with: items))
            case .search(let search): .search(try SealedConvert.convertSearch(search, with: items))
            case .deletion(let deletion): .deletion(try SealedConvert.convertDeletion(deletion, with: items))
            }
        }
    }

    struct DateCase: Decodable, Sendable, CustomTestStringConvertible {
        let date: String
        let gives: String?
        let token: String
        var testDescription: String { "\"\(date)\"" }
    }

    static func load() throws -> File { try SealedFixtures.load(File.self, "sealed-convert-fixture.json") }

    /// Test arguments can't throw, so a fixture that doesn't load gives none here;
    /// `theFixtureLoads` says why.
    static let file = try? load()
    static let cases = file?.cases ?? []
    static let dates = file?.dates ?? []

    static func items() throws -> SealedItems {
        SealedItems(key: SymmetricKey(data: Data(repeating: 7, count: 32)), keys: try SyncKeys(syncKey: load().syncKey))
    }
}

@Suite struct SealedConvertFixtureTests {
    @Test(arguments: SealedConvertFixture.cases)
    func convertsAsTheFixtureDoes(_ item: SealedConvertFixture.Case) throws {
        let items = try SealedConvertFixture.items()
        guard let expected = item.body else {
            #expect(throws: CannotConvert(field: try #require(item.cannotConvert))) { try item.convert(with: items) }
            return
        }
        let written = try item.convert(with: items).write()
        // By bytes: `==` on strings would pass another spelling of the same characters
        #expect(written == Data(expected.utf8), "\(String(decoding: written, as: UTF8.self))")
    }

    @Test(arguments: SealedConvertFixture.cases.filter { $0.body != nil })
    func isReadAsTheItemItWas(_ item: SealedConvertFixture.Case) throws {
        let items = try SealedConvertFixture.items()
        let body = try item.convert(with: items)
        let (kind, id, revKind, revId, token): (BodyItem.Kind, String, RevisionKind, String, String) = switch (item.item, body) {
        case (.note(let note), .note(let body)): (.note, note.id, .note, note.id, body.contentHash)
        case (.version(let version), .version(let body)): (.version, version.versionKey, .note, version.noteId, body.contentHash)
        case (.search(let search), .search(let body)): (.search, search.id, .search, search.id, body.contentHash)
        case (.deletion(let deletion), .deletion(let body)): (.note, deletion.id, .note, deletion.id, body.contentHash)
        default: throw CannotConvert(field: "another kind")
        }
        let rev = try items.keys.revisionId(revKind, id: revId, token: token)

        #expect(throws: Never.self) {
            try SealedBody.read(BodyItem(kind: kind, id: id, rev: rev), try body.write(), keys: items.keys)
        }
    }

    @Test(arguments: SealedConvertFixture.dates)
    func readsAndWritesDatesAsTheFixtureDoes(_ date: SealedConvertFixture.DateCase) throws {
        guard case .note(var note)? = SealedConvertFixture.cases.first?.item else { throw CannotConvert(field: "the first case") }
        (note.modifiedAt, note.contentHash, note.parentHash, note.hashChain) = (date.date, nil, nil, nil)

        let items = try SealedConvertFixture.items()
        let body = try SealedConvert.convertNote(note, with: items)

        #expect(body.contentHash == date.token)
        // A device that has such a note of its own makes the same one. From a line feed it can't make any
        if !date.date.utf8.contains(UInt8(ascii: "\n")) {
            #expect(try items.keys.legacyToken(kind: "note", id: note.id, stored: date.date) == date.token)
        }
        #expect(body.modifiedAt == date.gives ?? body.createdAt)
    }

    /// Fails with the read or decoding error itself.
    @Test func theFixtureLoads() throws {
        let file = try SealedConvertFixture.load()
        #expect(!file.dates.isEmpty)
        for kind in ["note", "version", "search", "deletion"] {
            #expect(file.cases.contains { $0.kind == kind && $0.body != nil }, "\(kind)")
            #expect(file.cases.contains { $0.kind == kind && $0.cannotConvert != nil }, "\(kind)")
        }
    }

    /// Decoding passes over a field that it doesn't know, which would then go untested.
    @Test func theFixtureHasNoFieldUnknownHere() throws {
        let file = try JSONDecoder().decode(JSONValue.self, from: SealedFixtures.data("sealed-convert-fixture.json"))
        #expect(SealedFixtures.names(file) == ["description", "syncKey", "cases", "dates"])

        let contents: Set = [
            "version", "createdAt", "content", "tags", "attachments", "syntaxLanguage", "wordWrap", "showPreview", "color",
            "contentHash", "parentHash",
        ]
        let known: [String: Set<String>] = [
            "note": contents.union([
                "id", "modifiedAt", "pinned", "archived", "archivedAt", "locked", "lockedAt", "deleted", "deletedAt", "hashChain",
            ]),
            "version": contents.union(["versionKey", "noteId", "syncedAt", "reason"]),
            "search": ["id", "name", "query", "order", "createdAt", "modifiedAt", "deleted", "deletedAt", "version"],
            "deletion": ["id", "deletedAt"],
        ]
        for item in SealedFixtures.cases("cases", in: file) {
            let names = SealedFixtures.names(item)
            #expect(names == ["name", "kind", "item", "body"] || names == ["name", "kind", "item", "cannotConvert"])
            guard case .string(let kind)? = SealedFixtures.field("kind", of: item),
                  let opened = SealedFixtures.field("item", of: item) else {
                Issue.record("a case without a kind or an item")
                continue
            }
            #expect(SealedFixtures.names(opened).subtracting(known[kind] ?? []) == [])
            for file in SealedFixtures.cases("attachments", in: opened) {
                #expect(SealedFixtures.names(file) == ["id", "filename", "mimeType", "size", "data"])
            }
        }
        for date in SealedFixtures.cases("dates", in: file) {
            #expect(SealedFixtures.names(date) == ["date", "gives", "token"])
        }
    }
}
