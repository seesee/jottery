import Foundation
import Testing

@testable import Jottery

/// The rules that sealed sync's clients share, run by web and the TUI too: what
/// the body inside a sealed item may be (docs/sealed-body-fixture.json), and what
/// happens to a revision chain and to a version that arrives
/// (docs/sealed-chain-fixture.json). If two clients read a body differently, one
/// of them locks a note out of sync or writes over part of it.
enum SealedFixtures {
    static func data(_ name: String) throws -> Data {
        // Up from this file to the repository root, which the simulator can read.
        let root = URL(fileURLWithPath: #filePath)
            .deletingLastPathComponent().deletingLastPathComponent()
            .deletingLastPathComponent().deletingLastPathComponent()
        return try Data(contentsOf: root.appendingPathComponent("docs/\(name)"))
    }

    static func load<File: Decodable>(_ type: File.Type, _ name: String) throws -> File {
        try JSONDecoder().decode(type, from: data(name))
    }

    /// The names of an object's fields, for a check that none goes untested.
    static func names(_ value: JSONValue?) -> Set<String> {
        guard case .object(let object)? = value else { return [] }
        return Set(object.keys)
    }

    static func cases(_ section: String, in file: JSONValue) -> [JSONValue] {
        guard case .object(let sections) = file, case .array(let cases)? = sections[section] else { return [] }
        return cases
    }

    static func field(_ name: String, of value: JSONValue) -> JSONValue? {
        guard case .object(let object) = value else { return nil }
        return object[name]
    }

    /// Equal only if every string is, byte for byte. `==` on strings would pass
    /// another spelling of the same characters.
    static func bytes(_ object: [String: JSONValue]) throws -> String {
        let encoder = JSONEncoder()
        encoder.outputFormatting = .sortedKeys
        // As numbers, so that failures can be read and `==` compares bytes
        return try encoder.encode(JSONValue.object(object)).reduce(into: "") { text, byte in
            text += byte < 0x80 ? String(UnicodeScalar(byte)) : "<\(byte)>"
        }
    }
}

// MARK: - Bodies

enum SealedBodyFixture {
    struct File: Decodable {
        let syncKey: Data
        let fields: [String: [String: Field]]
        let read: [ReadCase]
        let refused: [RefusedCase]
        let unwritable: [UnwritableCase]
    }

    struct Field: Decodable {
        let type: String
        let required: Bool
        let `default`: JSONValue?
    }

    struct ReadCase: Decodable, Sendable, CustomTestStringConvertible {
        let name, id, rev: String
        let kind: BodyItem.Kind
        let text: String?
        let body: [String: JSONValue]?
        let chainLength, nestedLists: Int?
        let gives: [String: JSONValue]
        let extra, attachmentExtra: Set<String>?
        var testDescription: String { name }

        var item: BodyItem { BodyItem(kind: kind, id: id, rev: rev) }

        func fields() throws -> [String: JSONValue] {
            if let body { return body }
            let text = try #require(text)
            return try JSONDecoder().decode([String: JSONValue].self, from: Data(text.utf8))
        }

        func bytes() throws -> Data {
            if let text { return Data(text.utf8) }
            return try JSONEncoder().encode(filledIn(fields(), chainLength, nestedLists))
        }

        func read(_ keys: SyncKeys) throws -> SealedBody {
            try SealedBody.read(item, bytes(), keys: keys)
        }

        func expected() throws -> String {
            try SealedFixtures.bytes(filledIn(gives, chainLength, nestedLists))
        }
    }

    struct RefusedCase: Decodable, Sendable, CustomTestStringConvertible {
        struct RevOf: Decodable, Sendable { let kind, id, token: String }

        let name, like, reason: String
        let id, rev, text, field: String?
        let revOf: RevOf?
        let set: [String: JSONValue]?
        let remove: [String]?
        let bytes: Data?
        let chainLength, nestedLists: Int?
        var testDescription: String { name }
    }

    struct UnwritableCase: Decodable, Sendable, CustomTestStringConvertible {
        let name, like, reason: String
        let field: String?
        let set: [String: JSONValue]?
        let chainLength, nestedLists: Int?
        var testDescription: String { name }
    }

    /// A case of each kind with a value in every field.
    static let full = [
        "note": "note: every field",
        "version": "version: every field, and an id from before UUIDs",
        "search": "search: every field",
        "deletion": "deletion of a note",
    ]

    // The server's 'noteId' is among them, but `read` has no use for it
    static let readKeys: Set = [
        "name", "kind", "id", "noteId", "rev", "body", "text", "chainLength", "nestedLists", "gives", "extra",
        "attachmentExtra",
    ]
    static let refusedKeys: Set = [
        "name", "like", "id", "noteId", "rev", "revOf", "set", "remove", "text", "bytes", "chainLength",
        "nestedLists", "reason", "field",
    ]
    static let unwritableKeys: Set = ["name", "like", "set", "chainLength", "nestedLists", "reason", "field"]

    static func load() throws -> File { try SealedFixtures.load(File.self, "sealed-body-fixture.json") }

    /// Test arguments can't throw, so a fixture that doesn't load gives none
    /// here; `theFixtureLoads` says why.
    static let file = try? load()
    static let read = file?.read ?? []
    static let refused = file?.refused ?? []
    static let unwritable = file?.unwritable ?? []

    static func called(_ name: String) throws -> ReadCase {
        try #require(read.first { $0.name == name })
    }

    static func refusal(_ reason: String, _ field: String?) throws -> BodyRefusal {
        let refusal: BodyRefusal? = switch (reason, field) {
        case ("unreadable", nil): .unreadable
        case ("field", let field?): .field(field)
        case ("wrongItem", nil): .wrongItem
        case ("wrongRevision", nil): .wrongRevision
        default: nil
        }
        return try #require(refusal, "unknown reason \(reason)")
    }

    static func keys() throws -> SyncKeys { try SyncKeys(syncKey: #require(file).syncKey) }

    /// Puts in what is too long to write out in the fixture.
    static func filledIn(
        _ body: [String: JSONValue], _ chainLength: Int?, _ nestedLists: Int?
    ) -> [String: JSONValue] {
        var filled = body
        if let chainLength {
            let made = (1..<chainLength).map { index in
                let digits = String(index)
                return JSONValue.string(String(repeating: "0", count: 22 - digits.count) + digits)
            }
            filled["hashChain"] = .array([body["contentHash"] ?? .null] + made)
        }
        if let nestedLists {
            filled["nested"] = (1..<nestedLists).reduce(JSONValue.array([])) { inner, _ in .array([inner]) }
        }
        return filled
    }

    /// What was read, field by field, so that `write` can't hide a mistake in
    /// reading. Fails if a known field is among the unknown ones.
    static func seen(_ body: SealedBody) throws -> [String: JSONValue] {
        func text(_ value: String?) -> JSONValue? { value.map(JSONValue.string) }
        func flag(_ value: Bool?) -> JSONValue? { value.map(JSONValue.bool) }
        func whole(_ value: Int) -> JSONValue { .integer(Int64(value)) }
        func texts(_ value: [String]) -> JSONValue { .array(value.map(JSONValue.string)) }
        func merged(_ known: [String: JSONValue?], _ extra: BodyExtra) throws -> [String: JSONValue] {
            #expect(Set(known.keys).isDisjoint(with: extra.keys))
            return known.compactMapValues { $0 }.merging(extra) { known, _ in known }
        }
        func attachments(_ list: [AttachmentBody]) throws -> JSONValue {
            .array(try list.map { item in
                .object(try merged([
                    "id": text(item.id), "filename": text(item.filename),
                    "mimeType": text(item.mimeType), "size": whole(item.size),
                ], item.extra))
            })
        }

        switch body {
        case .note(let note):
            return try merged([
                "id": text(note.id), "createdAt": text(note.createdAt), "modifiedAt": text(note.modifiedAt),
                "content": text(note.content), "tags": texts(note.tags),
                "attachments": attachments(note.attachments),
                "pinned": flag(note.pinned), "archived": flag(note.archived), "archivedAt": text(note.archivedAt),
                "locked": flag(note.locked), "lockedAt": text(note.lockedAt),
                "deleted": flag(note.deleted), "deletedAt": text(note.deletedAt), "version": whole(note.version),
                "wordWrap": flag(note.wordWrap), "syntaxLanguage": text(note.syntaxLanguage),
                "color": text(note.color), "contentHash": text(note.contentHash),
                "parentHash": text(note.parentHash), "hashChain": texts(note.hashChain),
            ], note.extra)
        case .version(let version):
            return try merged([
                "versionKey": text(version.versionKey), "noteId": text(version.noteId),
                "version": whole(version.version), "createdAt": text(version.createdAt),
                "syncedAt": text(version.syncedAt), "content": text(version.content), "tags": texts(version.tags),
                "attachments": attachments(version.attachments),
                "syntaxLanguage": text(version.syntaxLanguage), "wordWrap": flag(version.wordWrap),
                "color": text(version.color), "reason": text(version.reason),
                "contentHash": text(version.contentHash), "parentHash": text(version.parentHash),
            ], version.extra)
        case .search(let search):
            return try merged([
                "id": text(search.id), "name": text(search.name), "query": text(search.query),
                "order": whole(search.order), "createdAt": text(search.createdAt),
                "modifiedAt": text(search.modifiedAt), "deleted": flag(search.deleted),
                "deletedAt": text(search.deletedAt), "version": whole(search.version),
                "contentHash": text(search.contentHash), "hashChain": texts(search.hashChain),
            ], search.extra)
        case .deletion(let deletion):
            return try merged([
                "gone": .bool(true), "deletedAt": text(deletion.deletedAt),
                "contentHash": text(deletion.contentHash), "hashChain": texts(deletion.hashChain),
            ], deletion.extra)
        }
    }

    static func written(_ body: SealedBody) throws -> String {
        try SealedFixtures.bytes(JSONDecoder().decode([String: JSONValue].self, from: body.write()))
    }

    /// The body with one field changed. Only those that the fixture changes.
    static func changing(_ body: SealedBody, _ name: String, to value: JSONValue) throws -> SealedBody {
        func decoded<Value: Decodable>() throws -> Value {
            try JSONDecoder().decode(Value.self, from: JSONEncoder().encode(value))
        }
        func attachments() throws -> [AttachmentBody] {
            struct Attachment: Decodable {
                let id, filename, mimeType: String
                let size: Int
            }
            let list: [Attachment] = try decoded()
            return list.map {
                AttachmentBody(id: $0.id, filename: $0.filename, mimeType: $0.mimeType, size: $0.size, extra: [:])
            }
        }

        var isKnown = true
        let changed: SealedBody
        switch body {
        case .note(var note):
            switch name {
            case "id": note.id = try decoded()
            case "createdAt": note.createdAt = try decoded()
            case "modifiedAt": note.modifiedAt = try decoded()
            case "archivedAt": note.archivedAt = try decoded()
            case "lockedAt": note.lockedAt = try decoded()
            case "deletedAt": note.deletedAt = try decoded()
            case "version": note.version = try decoded()
            case "contentHash": note.contentHash = try decoded()
            case "hashChain": note.hashChain = try decoded()
            case "attachments": note.attachments = try attachments()
            case "nested": note.extra[name] = value
            default: isKnown = false
            }
            changed = .note(note)
        case .version(var version):
            switch name {
            case "versionKey": version.versionKey = try decoded()
            case "noteId": version.noteId = try decoded()
            case "version": version.version = try decoded()
            case "createdAt": version.createdAt = try decoded()
            case "syncedAt": version.syncedAt = try decoded()
            case "contentHash": version.contentHash = try decoded()
            default: isKnown = false
            }
            changed = .version(version)
        case .search(var search):
            switch name {
            case "id": search.id = try decoded()
            case "createdAt": search.createdAt = try decoded()
            case "modifiedAt": search.modifiedAt = try decoded()
            case "deletedAt": search.deletedAt = try decoded()
            case "version": search.version = try decoded()
            case "contentHash": search.contentHash = try decoded()
            case "hashChain": search.hashChain = try decoded()
            default: isKnown = false
            }
            changed = .search(search)
        case .deletion(var deletion):
            switch name {
            case "deletedAt": deletion.deletedAt = try decoded()
            case "contentHash": deletion.contentHash = try decoded()
            case "hashChain": deletion.hashChain = try decoded()
            default: isKnown = false
            }
            changed = .deletion(deletion)
        }
        try #require(isKnown, "\(name) can't be changed here yet")
        return changed
    }
}

@Suite struct SealedBodyFixtureTests {
    /// Fails with the read or decoding error itself, and if the fixture has
    /// something that these tests would pass over.
    @Test func theFixtureLoads() throws {
        _ = try SealedBodyFixture.load()
        let file = try SealedFixtures.load(JSONValue.self, "sealed-body-fixture.json")
        #expect(SealedFixtures.names(file) == [
            "description", "syncKey", "types", "fields", "read", "refused", "unwritable",
        ])

        let table = try #require(SealedFixtures.field("fields", of: file))
        #expect(SealedFixtures.names(table) == Set(SealedBodyFixture.full.keys).union(["attachment"]))
        for kind in SealedFixtures.names(table) {
            let fields = try #require(SealedFixtures.field(kind, of: table))
            for name in SealedFixtures.names(fields) {
                let field = try #require(SealedFixtures.field(name, of: fields))
                // A required field has nothing to stand in for it
                let isRequired = SealedFixtures.field("required", of: field) == .bool(true)
                let names = SealedFixtures.names(field).subtracting(isRequired ? [] : ["default"])
                #expect(names == ["type", "required"], "\(kind): \(name)")
            }
        }

        for item in SealedFixtures.cases("read", in: file) {
            #expect(SealedFixtures.names(item).subtracting(SealedBodyFixture.readKeys).isEmpty)
        }
        for item in SealedFixtures.cases("refused", in: file) {
            #expect(SealedFixtures.names(item).subtracting(SealedBodyFixture.refusedKeys).isEmpty)
            guard let revOf = SealedFixtures.field("revOf", of: item) else { continue }
            #expect(SealedFixtures.names(revOf) == ["kind", "id", "token"])
        }
        for item in SealedFixtures.cases("unwritable", in: file) {
            #expect(SealedFixtures.names(item).subtracting(SealedBodyFixture.unwritableKeys).isEmpty)
        }
        #expect(!SealedBodyFixture.read.isEmpty && !SealedBodyFixture.refused.isEmpty)
        #expect(!SealedBodyFixture.unwritable.isEmpty)
    }

    /// A field that is missing or null is refused, or has its default from the table.
    @Test(arguments: SealedBodyFixture.full.keys.sorted() + ["attachment"])
    func theTableOfFieldsIsWhatIsRead(_ kind: String) throws {
        let keys = try SealedBodyFixture.keys()
        let isAttachment = kind == "attachment"
        let item = try SealedBodyFixture.called(#require(SealedBodyFixture.full[isAttachment ? "note" : kind]))
        let body = try item.fields()

        /// The attachment, or the body itself
        func object(in body: [String: JSONValue]) throws -> [String: JSONValue] {
            guard isAttachment else { return body }
            guard case .array(let list)? = body["attachments"], case .object(let first)? = list.first
            else { throw BodyRefusal.field("attachments") }
            return first
        }

        // Without 'gone' it is no deletion
        for (name, field) in try #require(SealedBodyFixture.file?.fields[kind]) where name != "gone" {
            let whole = try object(in: body)
            try #require(whole[name] != nil, "\(name) has no value to take away")
            var missing = whole, null = whole
            missing[name] = nil
            null[name] = .some(.null)

            for changed in [missing, null] {
                let bytes = try JSONEncoder().encode(
                    isAttachment ? body.merging(["attachments": .array([.object(changed)])]) { $1 } : changed)
                if field.required {
                    #expect(throws: BodyRefusal.field(isAttachment ? "attachments" : name)) {
                        try SealedBody.read(item.item, bytes, keys: keys)
                    }
                    continue
                }
                var expected = field.default
                // A date's default is the name of another date
                if field.type == "date", case .string(let other)? = field.default { expected = body[other] }
                let seen = try SealedBodyFixture.seen(SealedBody.read(item.item, bytes, keys: keys))
                #expect(try object(in: seen)[name] == expected, "\(name)")
            }
        }
    }

    @Test(arguments: SealedBodyFixture.read)
    func hasTheRevItsBodyGives(_ item: SealedBodyFixture.ReadCase) throws {
        let body = try item.fields()
        guard case .string(let token)? = body["contentHash"] else { throw BodyRefusal.field("contentHash") }
        var id = item.id
        if case .string(let noteId)? = body["noteId"], item.kind == .version { id = noteId }
        let rev = try SealedBodyFixture.keys().revisionId(item.kind == .search ? .search : .note, id: id, token: token)
        #expect(item.rev == rev)
    }

    @Test(arguments: SealedBodyFixture.read)
    func isReadAsTheFixtureSays(_ item: SealedBodyFixture.ReadCase) throws {
        let body = try item.read(SealedBodyFixture.keys())
        let (extra, attachments): (BodyExtra, [AttachmentBody]) = switch body {
        case .note(let note): (note.extra, note.attachments)
        case .version(let version): (version.extra, version.attachments)
        case .search(let search): (search.extra, [])
        case .deletion(let deletion): (deletion.extra, [])
        }
        #expect(Set(extra.keys) == item.extra ?? [])
        #expect(Set(attachments.flatMap(\.extra.keys)) == item.attachmentExtra ?? [])
        #expect(try SealedFixtures.bytes(SealedBodyFixture.seen(body)) == item.expected())
    }

    @Test(arguments: SealedBodyFixture.read)
    func isWrittenBackWholeAndReadTheSameAgain(_ item: SealedBodyFixture.ReadCase) throws {
        let keys = try SealedBodyFixture.keys()
        let body = try item.read(keys)
        #expect(try SealedBodyFixture.written(body) == item.expected())
        let again = try SealedBody.read(item.item, body.write(), keys: keys)
        #expect(try SealedFixtures.bytes(SealedBodyFixture.seen(again)) == item.expected())
    }

    @Test(arguments: SealedBodyFixture.read)
    func anUnknownFieldNeverPassesForAKnownOne(_ item: SealedBodyFixture.ReadCase) throws {
        let fields = try #require(SealedBodyFixture.file).fields
        func adding(_ kind: String, to extra: BodyExtra, and more: [String] = []) throws -> BodyExtra {
            let known = try Array(#require(fields[kind]).keys) + more
            return known.reduce(into: extra) { $0[$1] = .string("wrong") }
        }
        func changed(_ attachments: [AttachmentBody]) throws -> [AttachmentBody] {
            try attachments.map {
                var attachment = $0
                attachment.extra = try adding("attachment", to: attachment.extra)
                return attachment
            }
        }

        let body: SealedBody
        switch try item.read(SealedBodyFixture.keys()) {
        case .note(var note):
            note.extra = try adding("note", to: note.extra, and: ["gone"])
            note.attachments = try changed(note.attachments)
            body = .note(note)
        case .version(var version):
            version.extra = try adding("version", to: version.extra, and: ["gone"])
            version.attachments = try changed(version.attachments)
            body = .version(version)
        case .search(var search):
            search.extra = try adding("search", to: search.extra, and: ["gone"])
            body = .search(search)
        case .deletion(var deletion):
            deletion.extra = try adding("deletion", to: deletion.extra)
            body = .deletion(deletion)
        }
        #expect(try SealedBodyFixture.written(body) == item.expected())
    }

    /// A date is kept as it was written, so the rest of the app has to read every form.
    @Test(arguments: SealedBodyFixture.read)
    func theAppReadsItsDates(_ item: SealedBodyFixture.ReadCase) {
        for name in ["createdAt", "modifiedAt", "archivedAt", "lockedAt", "deletedAt", "syncedAt"] {
            guard case .string(let date)? = item.gives[name] else { continue }
            #expect(Date(iso8601: date) != nil, "\(name): \(date)")
        }
    }

    @Test(arguments: SealedBodyFixture.refused)
    func isRefused(_ item: SealedBodyFixture.RefusedCase) throws {
        let keys = try SealedBodyFixture.keys()
        let like = try SealedBodyFixture.called(item.like)
        let rev = item.rev ?? like.rev
        if let of = item.revOf {
            #expect(try rev == keys.revisionId(#require(RevisionKind(rawValue: of.kind)), id: of.id, token: of.token))
        }

        let bytes: Data
        if let given = item.bytes ?? item.text.map({ Data($0.utf8) }) {
            bytes = given
        } else {
            var body = try like.fields()
            for name in item.remove ?? [] { body[name] = nil }
            body.merge(item.set ?? [:]) { _, changed in changed }
            bytes = try JSONEncoder().encode(SealedBodyFixture.filledIn(body, item.chainLength, item.nestedLists))
        }

        let expected = try SealedBodyFixture.refusal(item.reason, item.field)
        #expect(throws: expected) {
            try SealedBody.read(BodyItem(kind: like.kind, id: item.id ?? like.id, rev: rev), bytes, keys: keys)
        }
    }

    /// The error has the reason and the field, and so never the value.
    @Test(arguments: SealedBodyFixture.unwritable)
    func isNotWritten(_ item: SealedBodyFixture.UnwritableCase) throws {
        let like = try SealedBodyFixture.called(item.like)
        var body = try like.read(SealedBodyFixture.keys())
        var changes = item.set ?? [:]
        let made = try SealedBodyFixture.filledIn(like.fields(), item.chainLength, item.nestedLists)
        if item.chainLength != nil { changes["hashChain"] = made["hashChain"] }
        if item.nestedLists != nil { changes["nested"] = made["nested"] }
        try #require(!changes.isEmpty)
        for (name, value) in changes { body = try SealedBodyFixture.changing(body, name, to: value) }

        let expected = try SealedBodyFixture.refusal(item.reason, item.field)
        #expect(throws: expected) { try body.write() }
    }

    /// A date is text here, and an unknown number can be one that JSON can't hold.
    @Test func whatOnlyThisClientCanHoldIsNotWrittenEither() throws {
        let item = try SealedBodyFixture.called("note: every field")
        guard case .note(let note) = try item.read(SealedBodyFixture.keys()) else { throw BodyRefusal.wrongItem }

        for date in ["2025-01-01 14:30", "2025-01-01T14:30:00", "2025-02-30T00:00:00Z", ""] {
            var changed = note
            changed.modifiedAt = date
            #expect(throws: BodyRefusal.field("modifiedAt")) { try SealedBody.note(changed).write() }
        }
        for number in [Double.infinity, -.infinity, .nan] {
            var changed = note
            changed.extra["later"] = .double(number)
            #expect(throws: BodyRefusal.unreadable) { try SealedBody.note(changed).write() }
        }
    }
}

// MARK: - Chains

enum SealedChainFixture {
    struct File: Decodable {
        let repair: [Repair]
        let extend: [Extend]
        let placeOn: [PlaceOn]
        let versions: [Version]
    }

    struct Item: Decodable, Sendable {
        let contentHash, parentHash, acceptedToken: String?
        let hashChain: [String]?

        var state: ChainItem {
            ChainItem(
                contentHash: contentHash, parentHash: parentHash, hashChain: hashChain, acceptedToken: acceptedToken)
        }
    }

    struct Gives: Decodable, Sendable {
        let contentHash: String
        let parentHash: String?
        let hashChain: [String]

        var revision: Revision {
            Revision(contentHash: contentHash, parentHash: parentHash, hashChain: hashChain)
        }
    }

    struct Repair: Decodable, Sendable, CustomTestStringConvertible {
        let name: String
        let item: Item
        let chain: [String]
        var testDescription: String { name }
    }

    struct Extend: Decodable, Sendable, CustomTestStringConvertible {
        let name, newToken: String
        let item: Item
        let gives: Gives
        var testDescription: String { name }
    }

    struct PlaceOn: Decodable, Sendable, CustomTestStringConvertible {
        let name, newToken: String
        let item: Item
        let remoteChain: [String]
        let gives: Gives
        var testDescription: String { name }
    }

    struct Version: Decodable, Sendable, CustomTestStringConvertible {
        struct Held: Decodable, Sendable {
            let id: String
            let contentHash: String?
        }
        struct Pulled: Decodable, Sendable { let id, contentHash: String }

        let name: String
        let held: Held?
        let pulled: Pulled
        let action: Chain.VersionAction
        var testDescription: String { name }
    }

    static func load() throws -> File { try SealedFixtures.load(File.self, "sealed-chain-fixture.json") }

    static let file = try? load()
    static let repairs = file?.repair ?? []
    static let extends = file?.extend ?? []
    static let places = file?.placeOn ?? []
    static let versions = file?.versions ?? []
}

@Suite struct SealedChainFixtureTests {
    /// Fails with the read or decoding error itself, and if the fixture has
    /// something that these tests would pass over.
    @Test func theFixtureLoads() throws {
        _ = try SealedChainFixture.load()
        let file = try SealedFixtures.load(JSONValue.self, "sealed-chain-fixture.json")
        let revision: Set = ["contentHash", "parentHash", "hashChain"]
        let parts: [String: Set<String>] = [
            "item": revision.union(["acceptedToken"]), "gives": revision,
            "held": ["id", "contentHash"], "pulled": ["id", "contentHash"],
        ]
        let sections: [String: Set<String>] = [
            "repair": ["name", "item", "chain"],
            "extend": ["name", "item", "newToken", "gives"],
            "placeOn": ["name", "item", "remoteChain", "newToken", "gives"],
            "versions": ["name", "held", "pulled", "action"],
        ]

        #expect(SealedFixtures.names(file) == Set(sections.keys).union(["description"]))
        for (section, names) in sections {
            let cases = SealedFixtures.cases(section, in: file)
            #expect(!cases.isEmpty)
            for item in cases {
                #expect(SealedFixtures.names(item) == names)
                for (part, names) in parts {
                    guard case .object? = SealedFixtures.field(part, of: item) else { continue }
                    #expect(SealedFixtures.names(SealedFixtures.field(part, of: item)) == names)
                }
            }
        }
    }

    @Test(arguments: SealedChainFixture.repairs)
    func repairs(_ item: SealedChainFixture.Repair) {
        #expect(Chain.repair(item.item.state) == item.chain)
        var repaired = item.item.state
        repaired.hashChain = item.chain
        #expect(Chain.repair(repaired) == item.chain, "repaired again")
    }

    @Test(arguments: SealedChainFixture.extends)
    func putsANewTokenOnAChain(_ item: SealedChainFixture.Extend) {
        #expect(Chain.extend(item.item.state, with: item.newToken) == item.gives.revision)
    }

    @Test(arguments: SealedChainFixture.places)
    func putsANewTokenOnTheServersChain(_ item: SealedChainFixture.PlaceOn) {
        #expect(Chain.place(item.item.state, on: item.remoteChain, with: item.newToken) == item.gives.revision)
    }

    @Test func neverLetsGoOfTheAcceptedTokenHoweverLongTheChainGrows() {
        let accepted = SyncKeys.newToken()
        var item = ChainItem(contentHash: accepted, hashChain: [accepted], acceptedToken: accepted)
        for _ in 0..<3 * Chain.maxLength {
            let next = Chain.extend(item, with: SyncKeys.newToken())
            item.contentHash = next.contentHash
            item.hashChain = next.hashChain
        }
        #expect(item.hashChain?.count == Chain.maxLength)
        #expect(item.hashChain?.last == accepted)
    }

    @Test(arguments: SealedChainFixture.versions)
    func decidesWhatBecomesOfAVersion(_ item: SealedChainFixture.Version) {
        let held = item.held.map { (id: $0.id, contentHash: $0.contentHash) }
        let action = Chain.resolveVersion(held: held, pulled: (item.pulled.id, item.pulled.contentHash))
        #expect(action == item.action)
    }

    @Test(arguments: Chain.VersionAction.allCases)
    func theFixtureExpectsEveryAction(_ action: Chain.VersionAction) {
        #expect(SealedChainFixture.versions.contains { $0.action == action })
    }
}
