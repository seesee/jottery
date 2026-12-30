import CryptoKit
import Foundation
import Testing

@testable import Jottery

/// Items as they would go up, for these tests and those of `SealedClient`.
enum SealedSamples {
    static let key = SymmetricKey(data: Data(repeating: 9, count: 32))
    static let keys = try! SyncKeys(syncKey: Data(repeating: 3, count: 32))
    static let items = SealedItems(key: key, keys: keys)
    static let now = "2026-03-01T00:00:00.000Z"

    static let noteId = "11111111-1111-4111-8111-111111111111"
    static let searchId = "44444444-4444-4444-8444-444444444444"
    static let fileId = "33333333-3333-4333-8333-333333333333"
    static let versionId = "66666666-6666-4666-8666-666666666666"

    static func token(_ digit: Character) -> String { String(repeating: digit, count: 21) + "A" }

    static func sealed(_ text: String) throws -> String {
        try CryptoService.serializeEncryptedJSON(CryptoService.encryptText(text, key: key))
    }

    static func sealed(_ tags: [String]) throws -> String {
        try CryptoService.serializeEncryptedJSON(CryptoService.encryptStringArray(tags, key: key))
    }

    static func attachments(_ ids: [String] = [fileId], name: String = "photo.png") throws -> String {
        let refs = try ids.map {
            AttachmentRef(
                id: $0, filename: try sealed(name), mimeType: "image/png", size: 7, data: "blob-\($0)",
                thumbnailData: "thumb-\($0)", extra: try sealed(#"{"alt":"a boat"}"#)
            )
        }
        return String(decoding: try JSONEncoder().encode(refs), as: UTF8.self)
    }

    /// With a value in every field that a body has.
    static func note(id: String = noteId, content: String = "Dear diary") throws -> NoteRecord {
        NoteRecord(
            id: id, createdAt: "2026-01-01T00:00:00.000Z", modifiedAt: "2026-01-02T00:00:00.000Z",
            syncedAt: now, content: try sealed(content), tags: try sealed(["Work", "work stuff"]),
            attachments: try attachments(), pinned: true, archived: true, archivedAt: "2026-01-03T00:00:00.000Z",
            locked: true, lockedAt: "2026-01-04T00:00:00.000Z", deleted: true, deletedAt: "2026-01-05T00:00:00.000Z",
            version: 12, wordWrap: false, syntaxLanguage: "python", showPreview: true, color: "red",
            contentHash: token("a"), parentHash: token("b"), hashChain: "[\"\(token("a"))\",\"\(token("b"))\"]",
            needsSync: false, syncHash: token("a"), localDeletedAt: "2026-01-06T00:00:00.000Z", fromInbox: true,
            extra: try sealed(#"{"later":[1,2]}"#)
        )
    }

    static func version(key versionKey: String = versionId, of noteId: String = noteId) throws -> NoteVersionRecord {
        NoteVersionRecord(
            versionKey: versionKey, noteId: noteId, version: 11, createdAt: "2026-01-01T12:00:00.000Z",
            syncedAt: "2026-01-01T13:00:00.000Z", content: try sealed("Dear"), tags: try sealed(["Work"]),
            attachments: try attachments(), syntaxLanguage: "markdown", wordWrap: true, showPreview: true,
            color: "blue", reason: "sync", contentHash: token("b"), parentHash: token("c"), sent: true,
            extra: try sealed(#"{"later":true}"#)
        )
    }

    static func search() throws -> SavedSearchRepository.SavedSearchRecord {
        SavedSearchRepository.SavedSearchRecord(
            id: searchId, name: try sealed("At work"), query: try sealed("#work"), displayOrder: 3,
            createdAt: "2026-01-01T00:00:00.000Z", modifiedAt: "2026-01-02T00:00:00.000Z", syncedAt: now,
            deleted: true, deletedAt: "2026-01-05T00:00:00.000Z", version: 2, needsSync: false,
            contentHash: token("d"), parentHash: token("e"), hashChain: "[\"\(token("d"))\",\"\(token("e"))\"]",
            syncHash: token("d"), extra: try sealed(#"{"later":{}}"#)
        )
    }

    static func deletion(of id: String = noteId, kind: String = "note") -> DeletionRecord {
        DeletionRecord(
            kind: kind, id: id, deletedAt: "2026-01-07T00:00:00.000Z", token: token("f"),
            chain: "[\"\(token("f"))\",\"\(token("a"))\"]", sent: false, acceptedToken: token("a")
        )
    }

    /// A stored note, opened: two encryptions of a text are never the same.
    static func opened(_ note: NoteRecord) throws -> NoteRecord {
        var note = note
        note.content = try plain(note.content)
        note.tags = try plain(note.tags)
        note.attachments = try opened(attachments: note.attachments)
        note.extra = try note.extra.map(plain)
        return note
    }

    static func opened(_ version: NoteVersionRecord) throws -> NoteVersionRecord {
        var version = version
        version.content = try plain(version.content)
        version.tags = try plain(version.tags)
        version.attachments = try opened(attachments: version.attachments)
        version.extra = try version.extra.map(plain)
        return version
    }

    static func plain(_ text: String) throws -> String {
        String(decoding: try CryptoService.decrypt(CryptoService.parseEncryptedJSON(text), key: key), as: UTF8.self)
    }

    static func opened(attachments: String) throws -> String {
        let lines = try JSONDecoder().decode([AttachmentRef].self, from: Data(attachments.utf8)).map { ref -> String in
            let extra = try ref.extra.map(plain) ?? "-"
            let name = try plain(ref.filename)
            return "\(ref.id) \(name) \(ref.mimeType) \(ref.size) \(ref.data) \(ref.thumbnailData ?? "-") \(extra)"
        }
        return lines.joined(separator: "\n")
    }

    /// Every stored field, to compare two records by their bytes.
    static func columns(_ record: some Encodable) throws -> String {
        let encoder = JSONEncoder()
        encoder.outputFormatting = [.sortedKeys, .prettyPrinted, .withoutEscapingSlashes]
        return String(decoding: try encoder.encode(record), as: UTF8.self)
    }
}

/// Between what is stored and what is sent.
@Suite struct SealedItemsTests {
    private typealias S = SealedSamples

    private func body(_ item: SealedItem) throws -> SealedBody {
        try #require(try item.open(with: S.keys))
    }

    private func noteBody(_ note: NoteRecord) throws -> NoteBody {
        guard case .note(let body) = try body(S.items.outgoing(note).item) else { throw BodyRefusal.wrongItem }
        return body
    }

    private func versionBody(_ version: NoteVersionRecord) throws -> VersionBody {
        guard case .version(let body) = try body(S.items.outgoing(version).item) else { throw BodyRefusal.wrongItem }
        return body
    }

    private func searchBody(_ search: SavedSearchRepository.SavedSearchRecord) throws -> SearchBody {
        guard case .search(let body) = try body(S.items.outgoing(search).item) else { throw BodyRefusal.wrongItem }
        return body
    }

    private func expectSame(_ one: some Encodable, _ other: some Encodable) throws {
        let (one, other) = (try S.columns(one), try S.columns(other))
        #expect(one.hasSameBytes(as: other), "\(one)\n\(other)")
    }

    // MARK: - There and back

    @Test func aNoteComesBackAsItWas() throws {
        let note = try S.note()
        let back = try S.items.note(from: noteBody(note), held: note, at: S.now)
        try expectSame(S.opened(back), S.opened(note))
    }

    @Test func aVersionComesBackAsItWas() throws {
        for key in [S.versionId, S.versionId.uppercased(), "\(S.noteId):11", "\(S.noteId):local:\(S.versionId)"] {
            let version = try S.version(key: key)
            let back = try S.items.version(from: versionBody(version), held: version)
            try expectSame(S.opened(back), S.opened(version))
        }
    }

    @Test func aSearchComesBackAsItWas() throws {
        let search = try S.search()
        let back = try S.items.search(from: searchBody(search), at: S.now)
        #expect(try S.plain(back.name) == "At work" && S.plain(back.query) == "#work")
        #expect(try S.plain(#require(back.extra)) == #"{"later":{}}"#)
        var plain = back
        (plain.name, plain.query, plain.extra) = (search.name, search.query, search.extra)
        try expectSame(plain, search)
    }

    @Test(arguments: ["note", "search"]) func aDeletionComesBackAsSent(_ kind: String) throws {
        let deletion = S.deletion(kind: kind)
        let sent = try S.items.outgoing(deletion)
        guard case .deletion(let body) = try body(sent.item) else { throw BodyRefusal.wrongItem }
        var expected = deletion
        (expected.sent, expected.acceptedToken) = (true, deletion.token)
        let known = try #require(BodyItem.Kind(rawValue: kind))
        #expect(try S.items.deletion(from: body, of: known, id: deletion.id) == expected)
    }

    // MARK: - Each field is its own

    private func json(_ item: SealedItem) throws -> [String: JSONValue] {
        let text = try S.keys.openItem(ItemName(kind: item.kind, id: item.id, rev: item.rev), item.data)
        return try JSONDecoder().decode([String: JSONValue].self, from: Data(text.utf8))
    }

    /// Two that are swapped on the way out and again on the way in come back right.
    @Test(arguments: ["pinned", "archived", "locked", "deleted"])
    func aFlagIsNoOther(_ flag: String) throws {
        let flags = ["pinned", "archived", "locked", "deleted"]
        for value in [true, false] {
            var note = try S.note()
            (note.pinned, note.archived, note.locked, note.deleted) = (!value, !value, !value, !value)
            switch flag {
            case "pinned": note.pinned = value
            case "archived": note.archived = value
            case "locked": note.locked = value
            default: note.deleted = value
            }
            let sent = try json(S.items.outgoing(note).item)
            for name in flags { #expect(sent[name] == .bool((name == flag) == value), "\(name)") }

            let back = try S.items.note(from: noteBody(note), held: nil, at: S.now)
            let stored = [back.pinned, back.archived, back.locked, back.deleted]
            #expect(stored == flags.map { ($0 == flag) == value })
        }

        var search = try S.search()
        search.deleted = flag == "deleted"
        #expect(try json(S.items.outgoing(search).item)["deleted"] == .bool(search.deleted))
        #expect(try S.items.search(from: searchBody(search), at: S.now).deleted == search.deleted)
    }

    /// Texts, dates, hashes and numbers likewise. With the round trips above, this is the way
    /// back too.
    @Test func eachFieldGoesUnderItsOwnName() throws {
        func expect(_ item: SealedItem, _ expected: [String: String]) throws {
            let sent = try json(item)
            for (name, value) in expected {
                let seen: String? = switch sent[name] {
                case .string(let text)?: text
                case .integer(let number)?: String(number)
                default: nil
                }
                #expect(seen == value, "\(item.kind) \(name)")
            }
            // None that this list has forgotten
            let others: Set = [
                "tags", "attachments", "pinned", "archived", "locked", "deleted", "wordWrap", "hashChain", "later", "gone",
            ]
            #expect(Set(sent.keys).subtracting(others) == Set(expected.keys))
        }
        try expect(S.items.outgoing(S.note()).item, [
            "id": S.noteId, "createdAt": "2026-01-01T00:00:00.000Z", "modifiedAt": "2026-01-02T00:00:00.000Z",
            "archivedAt": "2026-01-03T00:00:00.000Z", "lockedAt": "2026-01-04T00:00:00.000Z",
            "deletedAt": "2026-01-05T00:00:00.000Z", "content": "Dear diary", "version": "12",
            "syntaxLanguage": "python", "color": "red", "contentHash": S.token("a"), "parentHash": S.token("b"),
        ])
        try expect(S.items.outgoing(S.version()).item, [
            "versionKey": S.versionId, "noteId": S.noteId, "createdAt": "2026-01-01T12:00:00.000Z",
            "syncedAt": "2026-01-01T13:00:00.000Z", "content": "Dear", "version": "11", "syntaxLanguage": "markdown",
            "color": "blue", "reason": "sync", "contentHash": S.token("b"), "parentHash": S.token("c"),
        ])
        try expect(S.items.outgoing(S.search()).item, [
            "id": S.searchId, "name": "At work", "query": "#work", "order": "3", "version": "2",
            "createdAt": "2026-01-01T00:00:00.000Z", "modifiedAt": "2026-01-02T00:00:00.000Z",
            "deletedAt": "2026-01-05T00:00:00.000Z", "contentHash": S.token("d"),
        ])
        try expect(S.items.outgoing(S.deletion()).item, [
            "deletedAt": "2026-01-07T00:00:00.000Z", "contentHash": S.token("f"),
        ])
    }

    /// With nothing in any field that can do without, and ids and hashes of every age.
    @Test func whatIsMissingStaysMissing() throws {
        for id in [S.noteId, "AAAAAAAA-BBBB-4CCC-8DDD-EEEEEEEEEEEE"] {
            var note = NoteRecord.new(encryptedContent: try S.sealed(""), encryptedTags: try S.sealed([String]()))
            (note.id, note.syncedAt, note.needsSync) = (id, S.now, false)
            note.syntaxLanguage = "Odd_one-2"
            note.contentHash = String(repeating: "0123456789abcdef", count: 4)
            (note.hashChain, note.syncHash) = ("[\"\(note.contentHash!)\"]", note.contentHash)
            let back = try S.items.note(from: noteBody(note), held: nil, at: S.now)
            try expectSame(S.opened(back), S.opened(note))

            var version = try S.version(of: id)
            (version.syntaxLanguage, version.wordWrap, version.showPreview, version.color) = (nil, nil, nil, nil)
            (version.parentHash, version.extra, version.attachments) = (nil, nil, "[]")
            let versionBack = try S.items.version(from: versionBody(version), held: nil)
            try expectSame(S.opened(versionBack), S.opened(version))
        }
    }

    /// Whatever another client may send comes through this one's storage whole, but for
    /// what a stored chain has no room for.
    @Test(arguments: SealedBodyFixture.read)
    func anotherClientsItemSurvivesThisOne(_ item: SealedBodyFixture.ReadCase) throws {
        let keys = try SealedBodyFixture.keys()
        let items = SealedItems(key: S.key, keys: keys)
        let read = try item.read(keys)

        let sent: SealedItem
        var expected: SealedBody
        switch read {
        case .note(var body):
            sent = try items.outgoing(items.note(from: body, held: nil, at: S.now)).item
            // Stored as this client's defaults, which is how every client shows it
            body.wordWrap = body.wordWrap ?? true
            body.syntaxLanguage = body.syntaxLanguage ?? "markdown"
            // The note's own token only comes first
            body.hashChain = Array(([body.contentHash] + body.hashChain.filter { $0 != body.contentHash }).prefix(50))
            // `repair` puts it in
            if let parent = body.parentHash, !body.hashChain.contains(parent) { body.hashChain.insert(parent, at: 1) }
            if body.color?.isEmpty == true { body.color = nil }
            if body.parentHash?.isEmpty == true { body.parentHash = nil }
            expected = .note(body)
        case .version(var body):
            sent = try items.outgoing(items.version(from: body, held: nil)).item
            if body.color?.isEmpty == true { body.color = nil }
            expected = .version(body)
        case .search(var body):
            sent = try items.outgoing(items.search(from: body, at: S.now)).item
            body.hashChain = Array(body.hashChain.prefix(50))
            expected = .search(body)
        case .deletion(var body):
            sent = try items.outgoing(items.deletion(from: body, of: item.kind, id: item.id)).item
            body.hashChain = Array(body.hashChain.prefix(50))
            // Nothing changes a deletion, so it's never written back
            body.extra = [:]
            expected = .deletion(body)
        }
        #expect(sent.id.hasSameBytes(as: item.id))
        #expect(sent.rev == item.rev)
        let back = try #require(try sent.open(with: keys))
        #expect(try SealedFixtures.bytes(SealedBodyFixture.seen(back)) == SealedFixtures.bytes(SealedBodyFixture.seen(expected)))
    }

    // MARK: - What only this device knows

    @Test func theDevicesOwnFieldsAreKept() throws {
        let note = try S.note()
        let body = try noteBody(note)
        #expect(body.extra.keys.sorted() == ["later"])

        let fresh = try S.items.note(from: body, held: nil, at: S.now)
        #expect(!fresh.showPreview && !fresh.fromInbox && fresh.localDeletedAt == S.now)
        let ref = try #require(try JSONDecoder().decode([AttachmentRef].self, from: Data(fresh.attachments.utf8)).first)
        #expect(ref.data == S.fileId && ref.thumbnailData == nil)

        // Out of the bin on the other device
        var restored = body
        (restored.deleted, restored.deletedAt) = (false, nil)
        #expect(try S.items.note(from: restored, held: note, at: S.now).localDeletedAt == nil)
        // In it, out of it and in it again: it hasn't been there since the first time
        var again = body
        again.deletedAt = "2026-02-05T00:00:00.000Z"
        #expect(try S.items.note(from: again, held: note, at: S.now).localDeletedAt == S.now)
        again.deletedAt = "2026-01-05T01:00:00+01:00"
        #expect(try S.items.note(from: again, held: note, at: S.now).localDeletedAt == note.localDeletedAt)
        // The state it was in is over
        var held = note
        (held.needsSync, held.onlyBinned, held.deletedElsewhere, held.syncHash) = (true, true, true, "other")
        try expectSame(S.opened(S.items.note(from: body, held: held, at: S.now)), S.opened(note))
    }

    /// A field that the server's copy lacks was taken away on another device.
    @Test func whatTheBodyLacksIsntFilledInFromTheHeldNote() throws {
        let note = try S.note()
        var body = try noteBody(note)
        (body.color, body.syntaxLanguage, body.wordWrap, body.extra, body.attachments) = (nil, nil, nil, [:], [])
        let stored = try S.items.note(from: body, held: note, at: S.now)
        #expect(stored.color == nil && stored.syntaxLanguage == "markdown" && stored.wordWrap)
        #expect(stored.extra == nil && stored.attachments == "[]")
    }

    @Test func nothingIsStoredInTheClear() throws {
        let note = try S.items.note(from: noteBody(S.note()), held: nil, at: S.now)
        let version = try S.items.version(from: versionBody(S.version()), held: nil)
        let search = try S.items.search(from: searchBody(S.search()), at: S.now)
        let stored = try S.columns(note) + S.columns(version) + S.columns(search)
        for secret in ["Dear", "Work", "photo", "boat", "At work", "#work", "later"] {
            #expect(!stored.contains(secret), "\(secret)")
        }
    }

    // MARK: - What the server is told

    @Test func whatTheServerSeesComesFromTheBody() throws {
        func rev(_ kind: RevisionKind, _ id: String, _ digit: Character) throws -> String {
            try S.keys.revisionId(kind, id: id, token: S.token(digit))
        }
        let note = try S.items.outgoing(S.note())
        #expect(note.item.kind == "note" && note.item.id == S.noteId && note.item.noteId == nil && !note.item.gone)
        #expect(try note.item.rev == rev(.note, S.noteId, "a") && note.item.ancestors == [rev(.note, S.noteId, "b")])
        #expect(note.item.blobs == [S.fileId] && note.token == S.token("a"))

        // The rev of the note state that it holds, which is how the server finds an ancestor
        let version = try S.items.outgoing(S.version())
        #expect(version.item.kind == "version" && version.item.id == S.versionId && version.item.noteId == S.noteId)
        #expect(try version.item.rev == rev(.note, S.noteId, "b") && version.item.ancestors.isEmpty)
        #expect(version.item.blobs == [S.fileId] && version.token == S.token("b"))

        let search = try S.items.outgoing(S.search())
        #expect(try search.item.rev == rev(.search, S.searchId, "d"))
        #expect(try search.item.ancestors == [rev(.search, S.searchId, "e")])
        #expect(search.item.noteId == nil && search.item.blobs.isEmpty)

        for (kind, of) in [("note", RevisionKind.note), ("search", .search)] {
            let deletion = try S.items.outgoing(S.deletion(kind: kind))
            #expect(deletion.item.kind == kind && deletion.item.gone && deletion.item.blobs.isEmpty)
            #expect(try deletion.item.rev == rev(of, S.noteId, "f"))
            #expect(try deletion.item.ancestors == [rev(of, S.noteId, "a")])
        }
    }

    /// What the server last took is among the ancestors, or every push would be a conflict.
    @Test func theChainIsRepairedOnTheWayOut() throws {
        var note = try S.note()
        (note.needsSync, note.syncHash) = (true, S.token("9"))
        note.hashChain = "[\"\(S.token("b"))\",\"not a token\"]"
        #expect(try noteBody(note).hashChain == [S.token("a"), S.token("9"), S.token("b")])
        // Not only passed over by whoever reads it
        #expect(try S.items.body(of: note).hashChain == [S.token("a"), S.token("9"), S.token("b")])
        #expect(try S.items.outgoing(note).item.ancestors.count == 2)
        note.hashChain = "not a list"
        #expect(try noteBody(note).hashChain == [S.token("a"), S.token("9"), S.token("b")])

        var deletion = S.deletion()
        deletion.chain = nil
        #expect(try S.items.body(of: deletion).hashChain == [S.token("f"), S.token("a")])
    }

    // MARK: - From before there were hashes

    @Test func aStateWithoutAHashHasTheTokenOfItsDate() throws {
        func legacy(_ kind: String, _ id: String, _ date: String) throws -> String {
            try S.keys.legacyToken(kind: kind, id: id, date: date)
        }
        for none in [nil, ""] {
            var note = try S.note()
            (note.contentHash, note.parentHash, note.hashChain) = (none, nil, nil)
            #expect(try S.items.outgoing(note).token == legacy("note", S.noteId, note.modifiedAt))
            #expect(try noteBody(note).hashChain == [legacy("note", S.noteId, note.modifiedAt)])

            var version = try S.version(key: "\(S.noteId):11")
            version.contentHash = none
            #expect(try S.items.outgoing(version).token == legacy("version", "\(S.noteId):11", version.createdAt))
            #expect(try versionBody(version).color == "blue")

            var search = try S.search()
            (search.contentHash, search.parentHash, search.hashChain) = (none, nil, nil)
            #expect(try S.items.outgoing(search).token == legacy("search", S.searchId, search.modifiedAt))

            var deletion = S.deletion()
            (deletion.token, deletion.chain, deletion.acceptedToken) = (none, nil, nil)
            #expect(try S.items.outgoing(deletion).token == legacy("note", S.noteId, deletion.deletedAt))
        }
    }

    /// The clients spell one time in different ways, and each makes the token by itself.
    @Test(arguments: [
        "2026-01-01T12:00:00.123Z", "2026-01-01T12:00:00.123999999Z", "2026-01-01T13:30:00.1239+01:30",
    ])
    func theTokenIsMadeFromTheTimeAndNotItsSpelling(_ date: String) throws {
        var version = try S.version(key: "\(S.noteId):11")
        (version.contentHash, version.createdAt) = (nil, date)
        #expect(try S.items.outgoing(version).token == S.keys.legacyToken(
            kind: "version", id: "\(S.noteId):11", date: "2026-01-01T12:00:00.123Z"
        ))
    }

    /// The first is put right in the body, but not every client reads it as the same time.
    @Test(arguments: ["2026-01-01 12:00:00", "2026-01-01", "2026-02-30T00:00:00Z", "2026-01-01T12:00:00.1234567891Z", "unknown"])
    func whatIsNoDateGoesIntoTheTokenAsItIs(_ date: String) throws {
        #expect(try S.keys.legacyToken(kind: "note", id: S.noteId, stored: date)
            == S.keys.legacyToken(kind: "note", id: S.noteId, date: date))
    }

    // MARK: - What has to be put right

    @Test(arguments: [
        // As they are
        ("2026-01-02T03:04:05.678Z", "2026-01-02T03:04:05.678Z"),
        ("2026-01-02T03:04:05Z", "2026-01-02T03:04:05Z"),
        ("2026-01-02T03:04:05.123456789+05:30", "2026-01-02T03:04:05.123456789+05:30"),
        // In UTC
        ("2026-01-02T03:04:05.1234567891234Z", "2026-01-02T03:04:05.123Z"),
        ("2026-01-02t03:04:05z", "2026-01-02T03:04:05.000Z"),
        ("2026-01-02 03:04:05", "2026-01-02T03:04:05.000Z"),
        ("2026-01-02T03:04", "2026-01-02T03:04:00.000Z"),
        ("2026-01-02", "2026-01-02T00:00:00.000Z"),
        ("2026-01-02T03:04:05+0100", "2026-01-02T02:04:05.000Z"),
        ("2026-01-02T03:04:05-08", "2026-01-02T11:04:05.000Z"),
        ("2026-01-02 03:04:05 +0000", "2026-01-02T03:04:05.000Z"),
        ("2026-01-02T03:04:05.Z", "2026-01-02T03:04:05.000Z"),
    ])
    func aDateIsPutRight(_ stored: String, _ sent: String) throws {
        #expect(FieldRules.date(from: stored) == sent)
        var note = try S.note()
        note.createdAt = stored
        #expect(try noteBody(note).createdAt == sent)
    }

    @Test(arguments: [
        "", "yesterday", "2026-13-01T00:00:00Z", "2026-02-30", "2026-02-30T00:00:00Z", "2025-02-29T00:00:00.000Z",
        "2026-02-30 10:00", "2026-01-02T24:00:01Z", "2026-01-02T03:04:05+25:00", "02/01/2026",
    ])
    func whatIsNoDateIsntGuessed(_ stored: String) {
        #expect(FieldRules.date(from: stored) == nil)
    }

    @Test(arguments: [
        ("2026-01-02T03:04:05Z", "2026-01-02T03:04:05.000Z"),
        ("2026-01-02T03:04:05.6Z", "2026-01-02T03:04:05.600Z"),
        // Cut and not rounded, and the same before 1970
        ("2026-01-02T03:04:05.9999Z", "2026-01-02T03:04:05.999Z"),
        ("1960-01-02T03:04:05.0019Z", "1960-01-02T03:04:05.001Z"),
        ("2026-01-01T00:30:00+01:00", "2025-12-31T23:30:00.000Z"),
        ("2025-12-31T23:30:00-01:00", "2026-01-01T00:30:00.000Z"),
        ("2024-03-01T00:00:00.5+00:01", "2024-02-29T23:59:00.500Z"),
        ("1500-03-01T00:00:00+00:01", "1500-02-28T23:59:00.000Z"),
        ("2026-02-28T20:00:00-08:00", "2026-03-01T04:00:00.000Z"),
        ("2026-01-02T03:04:05.678Z", "2026-01-02T03:04:05.678Z"),
    ])
    func aTimeHasOneSpelling(_ date: String, _ canonical: String) {
        #expect(FieldRules.canonicalDate(from: date) == canonical)
    }

    /// No edit would ever change it, so it doesn't hold the note back.
    @Test func aCreationDateThatIsNoneIsTheLastChange() throws {
        var note = try S.note()
        note.createdAt = "unknown"
        #expect(try noteBody(note).createdAt == note.modifiedAt)
    }

    @Test func aCountOutOfReachIsTheNearest() throws {
        for (stored, sent) in [(-1, 0), (Int.max, Int(Int32.max)), (7, 7)] {
            var note = try S.note(), version = try S.version(), search = try S.search()
            (note.version, version.version, search.version) = (stored, stored, stored)
            #expect(try noteBody(note).version == sent && versionBody(version).version == sent)
            #expect(try searchBody(search).version == sent)
        }
        for (stored, sent) in [(-1, 0), (Int.max, (1 << 53) - 1)] {
            var note = try S.note()
            note.attachments = note.attachments.replacingOccurrences(of: #""size":7"#, with: #""size":\#(stored)"#)
            #expect(try noteBody(note).attachments.map(\.size) == [sent])
        }
    }

    @Test func aPlaceOutOfReachIsNone() throws {
        for (stored, sent) in [(Int.max, 0), (Int.min, 0), (-4, -4), (1 << 53, 0), ((1 << 53) - 1, (1 << 53) - 1)] {
            var search = try S.search()
            search.displayOrder = stored
            #expect(try searchBody(search).order == sent)
        }
    }

    @Test func anEmptyNameIsNone() throws {
        var note = try S.note()
        (note.color, note.syntaxLanguage, note.parentHash) = ("", "", "")
        let body = try noteBody(note)
        #expect(body.color == nil && body.syntaxLanguage == nil && body.parentHash == nil)
        var version = try S.version()
        (version.color, version.syntaxLanguage, version.parentHash) = ("", "", "")
        let old = try versionBody(version)
        #expect(old.color == nil && old.syntaxLanguage == nil && old.parentHash == nil)
    }

    /// No client's body may have such a name. This device keeps it, and the others see none.
    @Test func aNameNoClientReadsIsLeftOut() throws {
        var note = try S.note()
        note.syntaxLanguage = "an odd one"
        #expect(try noteBody(note).syntaxLanguage == nil)
    }

    /// As the tags of an import could be anything.
    @Test func onlyATagThatIsNoTextIsLeftOut() throws {
        var note = try S.note()
        note.tags = try S.sealed(#"["one",2,null," ","","two"]"#)
        #expect(try noteBody(note).tags == ["one", " ", "", "two"])
        // From before tags were a list
        note.tags = try S.sealed("one, two")
        #expect(try noteBody(note).tags == ["one", "two"])
    }

    /// `decryptText` would drop the first character, and `==` wouldn't see the second.
    @Test func textIsSentToTheByte() throws {
        let text = "\u{FEFF}Cafe\u{301}\r\n\0"
        var note = try S.note(content: text)
        note.tags = try S.sealed([text])
        note.attachments = try S.attachments(name: "../\(text)/x")
        let body = try noteBody(note)
        #expect(body.content.hasSameBytes(as: text) && body.tags[0].hasSameBytes(as: text))
        #expect(body.attachments[0].filename.hasSameBytes(as: "../\(text)/x"))
        try expectSame(S.opened(S.items.note(from: body, held: note, at: S.now)), S.opened(note))
    }

    @Test func aFilenameFromBeforeTheyWereEncryptedIsSent() throws {
        var note = try S.note()
        note.attachments = #"[{"id":"\#(S.fileId)","filename":"old.txt","mimeType":"text/plain","size":1,"data":"x"}]"#
        #expect(try noteBody(note).attachments.map(\.filename) == ["old.txt"])
    }

    // MARK: - What can't be sent

    @Test func whatCantBeReadOrWrittenIsNamedAndNotShown() throws {
        let secret = "a secret, by itself"
        let unreadable = try TestCiphertext.foreign()
        func refused(_ field: String?, _ change: (inout NoteRecord) throws -> Void) throws {
            var note = try S.note()
            try change(&note)
            let error = #expect(throws: UnsendableItem.self) { try S.items.outgoing(note) }
            #expect(error == UnsendableItem(kind: "note", id: note.id, field: field))
            let shown = String(reflecting: error) + (error?.localizedDescription ?? "")
            #expect(!shown.contains(secret), "\(shown)")
        }
        // Not sent as empty: that would take them off the note everywhere
        for broken in [unreadable, secret, ""] {
            try refused("content") { $0.content = broken }
            try refused("tags") { $0.tags = broken }
            try refused("attachments") { $0.attachments = broken }
            try refused("extra") { $0.extra = broken }
        }
        try refused("tags") { $0.tags = try S.sealed("[\"\(secret)\"") }
        try refused("attachments") {
            $0.attachments = "[{\"id\":\"\(S.fileId)\",\"filename\":\"\(secret)\"}]"
        }
        try refused("attachments") { $0.attachments = try S.attachments(["\(secret)\n"]) }
        try refused("modifiedAt") { $0.modifiedAt = secret }
        try refused("archivedAt") { $0.archivedAt = secret }
        try refused("lockedAt") { $0.lockedAt = secret }
        try refused("deletedAt") { $0.deletedAt = secret }
        try refused("id") { $0.id = "no uuid" }
        try refused("contentHash") { $0.contentHash = secret }
    }

    @Test func theOtherKindsAreHeldToTheSame() throws {
        func fields(_ make: () throws -> OutgoingItem) -> UnsendableItem? {
            #expect(throws: UnsendableItem.self) { try make() }
        }
        var version = try S.version(key: "\(S.noteId):" + String(repeating: "9", count: 200))
        #expect(fields { try S.items.outgoing(version) }?.field == "versionKey")
        version = try S.version(key: "another:1")
        #expect(fields { try S.items.outgoing(version) }?.field == "versionKey")
        version = try S.version()
        version.syncedAt = ""
        #expect(fields { try S.items.outgoing(version) } == UnsendableItem(
            kind: "version", id: S.versionId, field: "syncedAt"
        ))
        var search = try S.search()
        search.query = "x"
        #expect(fields { try S.items.outgoing(search) } == UnsendableItem(
            kind: "search", id: S.searchId, field: "query"
        ))
        #expect(fields { try S.items.outgoing(S.deletion(kind: "version")) }?.field == "kind")
        for id in ["no uuid", "\(S.noteId)\n", ""] {
            #expect(fields { try S.items.outgoing(S.deletion(of: id)) }?.field == "id")
        }
        var deletion = S.deletion()
        deletion.deletedAt = "x"
        #expect(fields { try S.items.outgoing(deletion) }?.field == "deletedAt")
    }

    // MARK: - Opening

    @Test func anItemOpensOnlyAsItself() throws {
        let item = try S.items.outgoing(S.note()).item
        func with(kind: String = "note", id: String = S.noteId, rev: String? = nil, data: Data? = nil) -> SealedItem {
            SealedItem(
                kind: kind, id: id, noteId: nil, rev: rev ?? item.rev, ancestors: [], blobs: [], gone: false,
                data: data ?? item.data
            )
        }
        #expect(try with().open(with: S.keys) != nil)
        #expect(throws: SealedDataError.unreadable) { try with(id: S.versionId).open(with: S.keys) }
        #expect(throws: SealedDataError.unreadable) { try with(kind: "search").open(with: S.keys) }
        #expect(throws: SealedDataError.unreadable) { try with(rev: S.token("x")).open(with: S.keys) }
        #expect(throws: SealedDataError.unreadable) { try with(data: item.data.dropLast()).open(with: S.keys) }
        #expect(throws: SealedDataError.unreadable) {
            try with().open(with: SyncKeys(syncKey: Data(repeating: 4, count: 32)))
        }
        // From a later version of the app
        #expect(try with(kind: "folder").open(with: S.keys) == nil)
    }
}

enum TestCiphertext {
    /// Under a random key that no vault holds.
    static func foreign() throws -> String {
        try CryptoService.serializeEncryptedJSON(
            CryptoService.encryptText("under another key", key: SymmetricKey(size: .bits256))
        )
    }
}
