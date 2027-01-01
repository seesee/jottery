import CryptoKit
import Foundation

// What a move reads: the account as its server has it now, each item and file of it sealed under the new key.
// There's one way for an account from before sealed sync, whose items the shared rules convert
// (`SealedConvert`), and one for a sealed one that gets another key, whose bodies stay as they are.
//
// Nothing is stored here, and nothing is taken from this device's own copy of anything.

/// Why something can't be moved as it is.
struct MoveTrouble: Error, Equatable {
    let reason: MoveItem.Reason
    /// Which field of it is to blame.
    var field: String?
    /// A note that could go under another id.
    var canCopy = false

    init(_ reason: MoveItem.Reason, _ field: String? = nil) { (self.reason, self.field) = (reason, field) }

    /// Of something that has a field that no sealed account can have.
    init(field: String?) {
        self.field = field
        reason = switch field {
        case "id", "noteId", "versionKey", "attachments": .badId
        case "createdAt", "modifiedAt", "syncedAt", "deletedAt", "archivedAt", "lockedAt": .badDate
        default: .unreadable
        }
    }
}

/// A file that is there and can't be moved. `entry` is as of a `SourceItem`, where it could be had.
struct UnmovableFile: Error {
    let trouble: MoveTrouble
    var entry: String?
}

/// The account has something that only a later version of the app knows.
struct UnknownKind: Error {}

/// One item of the account.
protocol SourceItem: Sendable {
    var key: ItemKey { get }
    /// Of a version.
    var noteId: String? { get }
    var isGone: Bool { get }
    /// Every file that it names.
    var files: [String] { get }
    /// A hash of it as the server sent it, which tells whether it's still what the person was shown.
    var entry: String { get }
    /// Under the new key. Throws a `MoveTrouble` if no client could read it.
    func seal() throws -> SealedItem
    /// As much as can be read.
    func about() -> MoveItem.About
    /// What it calls one of its files, if that can be read.
    func nameOfFile(_ id: String) -> String?
    /// As a note, or a version of one, under ids that a sealed account can have. Nil if that can't be either. `to` is
    /// the id of the copied note. Without it a note gets one that follows from its id and what is in it: the same on
    /// every device that has the old key, and however often it's asked for.
    func copy(to: String?) -> ItemCopy?
}

extension SourceItem {
    func copy(to: String?) -> ItemCopy? { nil }
}

struct ItemCopy {
    enum Body { case note(NoteBody), version(VersionBody) }

    let body: Body
    /// Where its files are, and what they're called in the copy.
    let files: [(from: String, to: AttachmentBody)]
    /// For a version whose key says its number: one that says nothing of that.
    var otherKey: String?
    /// Of a version: or else the one in `body` was made under the new key.
    var hasHash = true
}

struct SourcePage {
    let items: [any SourceItem]
    let nextCursor: String
    let hasMore: Bool
    /// How many of what the server counts are on this page: items, or only the notes of an old account.
    let counted: Int
    /// And how many come after it, if it says so.
    let remaining: Int?
}

struct SourceFile {
    let sealed: Data
    let entry: String
}

/// Each request goes once. What fails is thrown, as the client does.
protocol MoveSource: Sendable {
    /// More things than any account has for each that `counted` and `remaining` count.
    var mostForEach: Int { get }
    var canAskForItems: Bool { get }
    func page(_ cursor: String) async throws -> SourcePage
    /// Under the new key. Nil if the server has none. Throws an `UnmovableFile` for one that can't be had.
    func file(_ id: String) async throws -> SourceFile?
    /// One by its name, if the server can be asked for that. Nil if it has none.
    func item(_ key: ItemKey) async throws -> (any SourceItem)?
    /// A file as the person added it, for a copy of its note.
    func contents(ofFile id: String) async throws -> Data?
}

private func hash(_ data: Data) -> String { Data(SHA256.hash(data: data)).base64EncodedString() }

extension SealedItems {
    /// Seal a body under the new keys, or say what of it no client could read.
    fileprivate func sealing(_ body: SealedBody, _ kind: BodyItem.Kind, _ id: String) throws -> SealedItem {
        do { return try seal(body, kind: kind, id: id).item } catch let item as UnsendableItem { throw MoveTrouble(field: item.field) }
    }
}

/// What a file is refused with that is there, but larger than this client reads or under an id that can't be asked for.
private func havingFile<Value>(
    isolation: isolated (any Actor)? = #isolation, _ ask: () async throws -> Value
) async throws -> Value {
    do {
        return try await ask()
    } catch SealedSyncError.replyTooLarge {
        throw UnmovableFile(trouble: MoveTrouble(.tooLarge))
    } catch SealedSyncError.notSendable {
        throw UnmovableFile(trouble: MoveTrouble(.badId, "id"))
    }
}

// MARK: - A sealed account

/// `client` has the keys that the account has now, and `items` the new ones.
struct SealedSource: MoveSource {
    let client: SealedClient
    let from: SyncKeys
    let items: SealedItems

    let mostForEach = 1
    let canAskForItems = true

    func page(_ cursor: String) async throws -> SourcePage {
        let page = try await client.pull(cursor: cursor)
        return SourcePage(
            items: try page.items.map { received -> any SourceItem in
                switch received {
                case .item(let item): return try source(item)
                case .unreadable(let kind, let id, let rev):
                    // What has no name can't be left behind either
                    guard let kind, let id else { throw SealedSyncError.unreadableReply }
                    guard BodyItem.Kind(rawValue: kind) != nil else { throw UnknownKind() }
                    return Unreadable(key: ItemKey(kind: kind, id: id), rev: rev)
                }
            },
            nextCursor: page.nextCursor, hasMore: page.hasMore, counted: page.items.count, remaining: page.remaining
        )
    }

    private func source(_ item: SealedItem) throws -> Item {
        guard let kind = BodyItem.Kind(rawValue: item.kind) else { throw UnknownKind() }
        return Item(item: item, kind: kind, from: from, items: items)
    }

    func item(_ key: ItemKey) async throws -> (any SourceItem)? {
        do { return try source(await client.item(kind: key.kind, id: key.id)) } catch SealedSyncError.notFound { return nil }
    }

    func file(_ id: String) async throws -> SourceFile? {
        guard let sealed = try await havingFile({ try await client.sealedFile(id: id) }) else { return nil }
        let entry = hash(sealed)
        guard let contents = try? from.openBlob(id: id, sealed) else {
            throw UnmovableFile(trouble: MoveTrouble(.unreadable), entry: entry)
        }
        return SourceFile(sealed: try items.keys.sealBlob(id: id, contents), entry: entry)
    }

    func contents(ofFile id: String) async throws -> Data? { nil }

    /// An entry of a page that is no item, but has a name.
    private struct Unreadable: SourceItem {
        let key: ItemKey
        let rev: String?

        var noteId: String? { nil }
        var isGone: Bool { false }
        var files: [String] { [] }
        var entry: String { hash(Data((rev ?? "").utf8)) }
        func seal() throws -> SealedItem { throw MoveTrouble(.unreadable) }
        func about() -> MoveItem.About { MoveItem.About() }
        func nameOfFile(_ id: String) -> String? { nil }
    }

    private struct Item: SourceItem {
        let item: SealedItem
        let kind: BodyItem.Kind
        let from: SyncKeys
        let items: SealedItems

        var key: ItemKey { ItemKey(kind: item.kind, id: item.id) }
        var noteId: String? { item.noteId }
        var isGone: Bool { item.gone }
        var files: [String] { item.blobs }
        var entry: String { hash(Data("\(item.rev)\n\(hash(item.data))".utf8)) }

        private var body: SealedBody? { (try? item.open(with: from)) ?? nil }

        func seal() throws -> SealedItem {
            guard let body else { throw MoveTrouble(.unreadable) }
            return try items.sealing(body, kind, item.id)
        }

        func about() -> MoveItem.About {
            switch body {
            case .note(let note)?:
                .init(title: DecryptedNote.linkTitle(content: note.content, tags: note.tags), date: note.modifiedAt)
            case .version(let version)?:
                .init(title: DecryptedNote.linkTitle(content: version.content, tags: version.tags), date: version.createdAt)
            case .search(let search)?: .init(title: search.name, date: search.modifiedAt)
            case .deletion(let deletion)?: .init(date: deletion.deletedAt)
            case nil: .init()
            }
        }

        func nameOfFile(_ id: String) -> String? {
            let attachments: [AttachmentBody] = switch body {
            case .note(let note)?: note.attachments
            case .version(let version)?: version.attachments
            case .search?, .deletion?, nil: []
            }
            return attachments.first { $0.id.hasSameBytes(as: id) }?.filename
        }
    }
}

// MARK: - An account from before sealed sync

/// `oldKeys` are the key that the account's wrapped key holds, and this vault's own if that is another: what one of them
/// opens is readable. `knownFiles` are those that the pages needn't bring.
struct OldSource: MoveSource {
    let client: SealedClient
    let oldKeys: [SymmetricKey]
    let knownFiles: [String]
    let items: SealedItems

    /// A server of version 1 counts only notes.
    let mostForEach = 100
    let canAskForItems = false

    func page(_ cursor: String) async throws -> SourcePage {
        let page = try await client.oldPage(cursor: cursor, knownFiles: knownFiles)
        // A deletion first: were a server to have a note and its deletion, the note has to win
        let found = try [(page.deletions, Entry.What.deletion), (page.notes, .note), (page.versions, .version), (page.searches, .search)]
            .flatMap { entries, what in try entries.map { try Entry($0, what, oldKeys: oldKeys, items: items) } }
        guard !page.hasMore || !found.isEmpty else { throw SealedSyncError.unreadableReply }
        return SourcePage(
            items: found, nextCursor: page.nextCursor, hasMore: page.hasMore, counted: page.notes.count,
            remaining: page.totalCount.map { max($0 - page.notes.count, 0) }
        )
    }

    func item(_ key: ItemKey) async throws -> (any SourceItem)? { nil }

    func file(_ id: String) async throws -> SourceFile? {
        guard let (contents, entry) = try await opened(id) else { return nil }
        return SourceFile(sealed: try items.keys.sealBlob(id: id, contents), entry: entry)
    }

    func contents(ofFile id: String) async throws -> Data? { try await opened(id)?.contents }

    private func opened(_ id: String) async throws -> (contents: Data, entry: String)? {
        guard let stored = try await havingFile({ try await client.oldFile(id: id) }) else { return nil }
        let entry = hash(stored)
        guard let contents = oldKeys.lazy.compactMap({ try? SealedFiles.contents(of: stored, key: $0) }).first else {
            throw UnmovableFile(trouble: MoveTrouble(.unreadable), entry: entry)
        }
        return (contents, entry)
    }

    /// The names that no sealed account can have, each made into one that it can: the same on every device that has
    /// the old key, whichever client it runs.
    private static func newId(_ kind: String, _ id: String, key: SymmetricKey) -> String {
        var bytes = Array(HMAC<SHA256>.authenticationCode(for: Data("jottery/copy\n\(kind)\n\(id)".utf8), using: key).prefix(16))
        bytes[6] = bytes[6] & 0x0F | 0x40 // a UUID of version 4
        bytes[8] = bytes[8] & 0x3F | 0x80
        let hex = bytes.map { String(format: "%02x", $0) }.joined()
        var groups: [Substring] = [], rest = hex[...]
        for length in [8, 4, 4, 4, 12] {
            groups.append(rest.prefix(length))
            rest = rest.dropFirst(length)
        }
        return groups.joined(separator: "-")
    }

    /// Something as version 1 sends it. Null is as good as missing.
    private struct Entry: SourceItem {
        enum What { case note, version, search, deletion }

        private let fields: [String: JSONValue]
        private let what: What
        private let oldKeys: [SymmetricKey]
        private let items: SealedItems
        let key: ItemKey
        let noteId: String?

        /// Throws for one without an id of its own, which can't be named to anybody.
        init(_ value: JSONValue, _ what: What, oldKeys: [SymmetricKey], items: SealedItems) throws {
            guard case .object(let fields) = value, let id = fields[what == .version ? "versionKey" : "id"]?.string else {
                throw SealedSyncError.unreadableReply
            }
            let noteId = fields["noteId"]?.string
            guard what != .version || noteId != nil else { throw SealedSyncError.unreadableReply }
            (self.fields, self.what, self.oldKeys, self.items) = (fields, what, oldKeys, items)
            let kind: BodyItem.Kind = switch what {
            case .note, .deletion: .note
            case .version: .version
            case .search: .search
            }
            key = ItemKey(kind: kind.rawValue, id: id)
            self.noteId = what == .version ? noteId : nil
        }

        var isGone: Bool { what == .deletion }

        /// Also of one that doesn't open.
        var files: [String] {
            guard what == .note || what == .version else { return [] }
            return (fields["attachments"]?.array ?? []).compactMap { if case .object(let file) = $0 { file["id"]?.string } else { nil } }
        }

        var entry: String {
            let encoder = JSONEncoder()
            encoder.outputFormatting = .sortedKeys
            return hash((try? encoder.encode(fields)) ?? Data())
        }

        // MARK: Reading

        /// It's there, and of another type.
        private func given<Value>(_ field: String, _ read: (JSONValue) -> Value?, in fields: [String: JSONValue]? = nil) throws -> Value? {
            guard let value = (fields ?? self.fields)[field]?.ifPresent else { return nil }
            guard let found = read(value) else { throw MoveTrouble(.unreadable, field) }
            return found
        }

        private func text(_ field: String) throws -> String? { try given(field, \.string) }
        private func flag(_ field: String) throws -> Bool? { try given(field, \.bool) }
        private func whole(_ field: String) throws -> Int? { try given(field) { $0.integer.map(Int.init) } }

        private func list(_ field: String) throws -> [JSONValue] { try given(field, \.array) ?? [] }

        private func texts(_ field: String) throws -> [String] {
            try list(field).map { entry in
                guard let text = entry.string else { throw MoveTrouble(.unreadable, field) }
                return text
            }
        }

        /// Exactly the text that was encrypted, with a byte order mark.
        private func opened(_ field: String, _ stored: String?) throws -> String {
            guard let stored, let text = oldKeys.lazy.compactMap({ try? SealedItems.text(stored, key: $0) }).first else {
                throw MoveTrouble(.unreadable, field)
            }
            return text
        }

        private func opened(_ field: String) throws -> String { try opened(field, text(field)) }

        /// Each entry is a tag, or several in a list. What is no text is left out.
        private func openedTags() throws -> [String] {
            try texts("tags").flatMap { entry -> [String] in
                guard let json = try? JSONDecoder().decode(JSONValue.self, from: Data(opened("tags", entry).utf8)) else {
                    throw MoveTrouble(.unreadable, "tags")
                }
                return (json.array ?? [json]).compactMap(\.string)
            }
        }

        private func openedFiles() throws -> [OpenedAttachment] {
            try list("attachments").map { entry in
                guard case .object(let file) = entry, let id = file["id"]?.string, let name = file["filename"]?.string else {
                    throw MoveTrouble(.unreadable, "attachments")
                }
                return OpenedAttachment(
                    id: id,
                    // Old clients sent a name as it was
                    filename: AttachmentFilename.isEncrypted(name) ? try opened("attachments", name) : name,
                    mimeType: try given("mimeType", \.string, in: file) ?? "",
                    size: try given("size", { $0.integer.map(Int.init) }, in: file) ?? 0
                )
            }
        }

        private func openedNote() throws -> OpenedNote {
            OpenedNote(
                id: key.id, createdAt: try text("createdAt") ?? "", modifiedAt: try text("modifiedAt") ?? "",
                content: try opened("content"), tags: try openedTags(), attachments: try openedFiles(), pinned: try flag("pinned"),
                archived: try flag("archived"), archivedAt: try text("archivedAt"), locked: try flag("locked"),
                lockedAt: try text("lockedAt"), deleted: try flag("deleted"), deletedAt: try text("deletedAt"),
                version: try whole("version") ?? 0, wordWrap: try flag("wordWrap"), syntaxLanguage: try text("syntaxLanguage"),
                color: try text("color"), contentHash: try text("contentHash"), parentHash: try text("parentHash"),
                hashChain: fields["hashChain"]?.ifPresent == nil ? nil : try texts("hashChain")
            )
        }

        private func openedVersion() throws -> OpenedVersion {
            OpenedVersion(
                versionKey: key.id, noteId: noteId ?? "", version: try whole("version") ?? 0, createdAt: try text("createdAt") ?? "",
                syncedAt: try text("syncedAt"), content: try opened("content"), tags: try openedTags(),
                attachments: try openedFiles(), syntaxLanguage: try text("syntaxLanguage"), wordWrap: try flag("wordWrap"),
                color: try text("color"), reason: try text("reason"), contentHash: try text("contentHash"),
                parentHash: try text("parentHash")
            )
        }

        private func openedSearch() throws -> OpenedSearch {
            OpenedSearch(
                id: key.id, name: try opened("name"), query: try opened("query"), order: try whole("order"),
                createdAt: try text("createdAt") ?? "", modifiedAt: try text("modifiedAt") ?? "", deleted: try flag("deleted"),
                deletedAt: try text("deletedAt"), version: try whole("version") ?? 0
            )
        }

        // MARK: Converting

        func seal() throws -> SealedItem {
            do {
                switch what {
                case .note: return try items.sealing(.note(SealedConvert.convertNote(openedNote(), with: items)), .note, key.id)
                case .version:
                    return try items.sealing(.version(SealedConvert.convertVersion(openedVersion(), with: items)), .version, key.id)
                case .search:
                    return try items.sealing(.search(SealedConvert.convertSearch(openedSearch(), with: items)), .search, key.id)
                case .deletion:
                    let deletion = OpenedDeletion(id: key.id, deletedAt: try text("deletedAt") ?? "")
                    return try items.sealing(.deletion(SealedConvert.convertDeletion(deletion, with: items)), .note, key.id)
                }
            } catch let refusal as CannotConvert {
                var trouble = MoveTrouble(field: refusal.field)
                // What is wrong can be its id, or those of its files
                trouble.canCopy = what == .note && trouble.reason == .badId && copy(to: nil) != nil
                throw trouble
            }
        }

        func about() -> MoveItem.About {
            let (title, dates): (String?, [String]) = switch what {
            case .note: (title, ["modifiedAt", "createdAt"])
            case .version: (title, ["createdAt", "syncedAt"])
            case .search: (try? opened("name"), ["modifiedAt", "createdAt"])
            case .deletion: (nil, ["deletedAt"])
            }
            // The server's word, so only if it is one
            return MoveItem.About(title: title, date: dates.lazy.compactMap { SealedJoinRules.readOldDate(fields[$0]?.string) }.first)
        }

        private var title: String? {
            (try? opened("content")).map { DecryptedNote.linkTitle(content: $0, tags: (try? openedTags()) ?? []) }
        }

        func nameOfFile(_ id: String) -> String? {
            guard what == .note || what == .version else { return nil }
            return (try? openedFiles())?.first { $0.id.hasSameBytes(as: id) }?.filename
        }

        // MARK: A copy

        func copy(to: String?) -> ItemCopy? {
            switch what {
            case .note:
                guard var note = try? openedNote() else { return nil }
                let files = move(&note.attachments, &note.content)
                note.id = to ?? OldSource.newId("note", "\(key.id)\n\(CopiedState(note).json)", key: oldKeys[0])
                guard let body = try? SealedConvert.convertNote(note, with: items),
                      (try? items.sealing(.note(body), .note, body.id)) != nil else { return nil }
                return ItemCopy(body: .note(body), files: paired(files, body.attachments))
            case .version:
                guard var version = try? openedVersion(), let noteId else { return nil }
                let to = to ?? noteId
                let otherKey = OldSource.newId("version", "\(to)\n\(key.id)", key: oldKeys[0])
                let number = key.id.utf8.starts(with: "\(noteId):".utf8) ? String(decoding: key.id.utf8.dropFirst(noteId.utf8.count + 1), as: UTF8.self) : ""
                let isNumber = (1...15).contains(number.utf8.count) && number.utf8.allSatisfy { (0x30...0x39).contains($0) }
                let files = move(&version.attachments, &version.content)
                (version.noteId, version.versionKey) = (to, isNumber ? "\(to):\(number)" : otherKey)
                guard let body = try? SealedConvert.convertVersion(version, with: items),
                      (try? items.sealing(.version(body), .version, body.versionKey)) != nil else { return nil }
                return ItemCopy(
                    body: .version(body), files: paired(files, body.attachments), otherKey: otherKey,
                    hasHash: SealedJoinRules.realToken(version.contentHash) != nil
                )
            case .search, .deletion:
                return nil
            }
        }

        /// Give the files ids that they can have, in the text too. Returns those from before.
        private func move(_ attachments: inout [OpenedAttachment], _ content: inout String) -> [String] {
            let before = attachments.map(\.id)
            attachments = attachments.map { file in
                let id = FieldRules.isUUID(file.id) ? file.id : OldSource.newId("file", file.id, key: oldKeys[0])
                return OpenedAttachment(id: id, filename: file.filename, mimeType: file.mimeType, size: file.size)
            }
            let moved = Dictionary(zip(before, attachments.map(\.id)).filter { $0 != $1 }) { first, _ in first }
            content = NoteCombining.content(content, followingCopies: moved)
            return before
        }

        private func paired(_ from: [String], _ to: [AttachmentBody]) -> [(from: String, to: AttachmentBody)] { Array(zip(from, to)) }
    }
}

/// What the id of a copied note follows from, besides its own: everything in it but what a server counts or is made
/// under a key. Byte for byte as the web client writes it, so that two devices make one copy of a state, not two.
struct CopiedState {
    let json: String

    init(_ note: OpenedNote) {
        var fields: [String] = []
        func add(_ name: String, _ value: String?) { if let value { fields.append("\"\(name)\":\(value)") } }
        func text(_ value: String?) -> String? { value.map(Self.quoted) }
        func flag(_ value: Bool?) -> String? { value.map { $0 ? "true" : "false" } }

        add("createdAt", text(note.createdAt))
        add("content", text(note.content))
        add("tags", "[\(note.tags.map(Self.quoted).joined(separator: ","))]")
        add("attachments", "[" + note.attachments.map { file in
            "{\"id\":\(Self.quoted(file.id)),\"filename\":\(Self.quoted(file.filename)),"
                + "\"mimeType\":\(Self.quoted(file.mimeType)),\"size\":\(file.size)}"
        }.joined(separator: ",") + "]")
        add("syntaxLanguage", text(note.syntaxLanguage))
        add("wordWrap", flag(note.wordWrap))
        add("color", text(note.color))
        add("id", text(note.id))
        add("modifiedAt", text(note.modifiedAt))
        add("pinned", flag(note.pinned))
        add("archived", flag(note.archived))
        add("archivedAt", text(note.archivedAt))
        add("locked", flag(note.locked))
        add("lockedAt", text(note.lockedAt))
        add("deleted", flag(note.deleted))
        add("deletedAt", text(note.deletedAt))
        json = "{\(fields.joined(separator: ","))}"
    }

    /// As `JSON.stringify` does it.
    private static func quoted(_ text: String) -> String {
        var quoted = "\""
        for scalar in text.unicodeScalars {
            switch scalar {
            case "\"": quoted += "\\\""
            case "\\": quoted += "\\\\"
            case "\u{8}": quoted += "\\b"
            case "\u{9}": quoted += "\\t"
            case "\u{A}": quoted += "\\n"
            case "\u{C}": quoted += "\\f"
            case "\u{D}": quoted += "\\r"
            case "\u{0}"..."\u{1F}": quoted += String(format: "\\u%04x", scalar.value)
            default: quoted.unicodeScalars.append(scalar)
            }
        }
        return quoted + "\""
    }
}
