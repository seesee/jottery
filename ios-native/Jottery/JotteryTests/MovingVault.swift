import CryptoKit
import Foundation
import GRDB
import os
import Testing

@testable import Jottery

/// Accounts to move to a new sealed copy, what they're to become, and a device that does it.

/// The passwords that a move is tested with.
typealias Quick = MadeUp.Quick

/// `a-note` of so and so many: an id that says its number.
func ID(_ number: Int) -> String { String(format: "%08d-1111-4111-8111-111111111111", number) }

enum Dates {
    static let early = "2026-03-01T09:00:00.000Z"
    static let late = "2026-05-01T09:00:00.000Z"
}

/// What the server has for everybody, opened with the key that a password gives.
struct OpenedAccount {
    struct Item: Equatable {
        let body: SealedBody
        let rev: String
        let ancestors, blobs: [String]
        let noteId: String?
    }

    let keys: SyncKeys
    var items: [String: Item] = [:]
    var files: [String: String] = [:]

    init(_ vault: FakeSealedServer.Vault, with keys: SyncKeys) throws {
        self.keys = keys
        for item in vault.items.values.map(\.item) {
            let body = try #require(try item.sealed.open(with: keys), "\(item.name) opens")
            items[item.name] = Item(body: body, rev: item.rev, ancestors: item.ancestors, blobs: item.blobs.sorted(), noteId: item.noteId)
        }
        for (id, sealed) in vault.blobs { files[id] = String(decoding: try keys.openBlob(id: id, sealed), as: UTF8.self) }
    }

    func text(_ id: String) -> String? {
        switch items["note \(id)"]?.body {
        case .note(let note)?: note.content
        case .deletion?: "deleted"
        default: nil
        }
    }

    /// The texts of a note's versions.
    func history(_ id: String) -> [String] {
        items.values.compactMap { if case .version(let version) = $0.body, version.noteId == id { version.content } else { nil } }.sorted()
    }
}

// MARK: - An account of version 1

extension OldAccount {
    /// Some clients sent a list, and some each tag by itself.
    private static func sealed(_ tags: [String]) throws -> [String] {
        func sealed(_ value: some Encodable) throws -> String { try ChangeVault.sealed(String(decoding: JSONEncoder().encode(value), as: UTF8.self)) }
        return try tags.count > 2 ? [sealed(tags)] : tags.map(sealed)
    }

    static func file(_ id: String, _ name: String? = nil) throws -> AttachmentRef {
        AttachmentRef(id: id, filename: try ChangeVault.sealed(name ?? "file \(Int(id.prefix(8)) ?? 0).txt"), mimeType: "text/plain", size: 6, data: id)
    }

    /// A file as that server keeps it.
    static func blob(_ text: String, key: SymmetricKey = ChangeVault.key) throws -> Data { try SealedFiles.blob(of: Data(text.utf8), key: key) }

    mutating func plantFiles(_ numbers: [Int]) throws { for n in numbers { plantFile(ID(n), try Self.blob("file \(n)")) } }

    /// `content` is as it's stored, if that isn't the text encrypted.
    mutating func plantNote(
        _ id: String, _ text: String? = nil, tags: [String] = [], files: [AttachmentRef] = [], content: String? = nil,
        created: String = Dates.early, modified: String = Dates.early, chain: [String]? = nil, _ change: (inout SyncNote) -> Void = { _ in },
        deleted: Bool = false, pinned: Bool = false
    ) throws {
        let hash = SealedDevice.hash("note \(id.prefix(8))")
        var note = SyncNote(
            id: id, createdAt: created, modifiedAt: modified, content: try content ?? ChangeVault.sealed(text ?? "text \(id)"),
            tags: try tags.isEmpty ? [] : Self.sealed(tags), attachments: files, pinned: pinned, archived: false, deleted: deleted,
            deletedAt: deleted ? Dates.late : nil, version: 1, contentHash: chain?.first ?? hash, hashChain: chain ?? [hash]
        )
        change(&note)
        store(note)
    }

    mutating func plantVersion(
        of noteId: String, _ number: Int, _ text: String? = nil, key: String? = nil, files: [AttachmentRef] = [], content: String? = nil,
        hasHash: Bool = true
    ) throws {
        store(SyncNoteVersion(
            versionKey: key ?? "\(noteId):\(number)", noteId: noteId, version: number, createdAt: Dates.early, syncedAt: Dates.early,
            content: try content ?? ChangeVault.sealed(text ?? "text \(noteId) at \(number)"), tags: [], attachments: files, reason: "sync",
            contentHash: hasHash ? SealedDevice.hash("\(noteId.prefix(8)) at \(number)") : nil
        ))
    }

    mutating func plantSearch(_ id: String, deleted: Bool = false) throws {
        store(SyncSavedSearch(
            id: id, name: try ChangeVault.sealed("search \(id)"), query: try ChangeVault.sealed("#work"), order: 1, createdAt: Dates.early,
            modifiedAt: Dates.early, deleted: deleted, deletedAt: deleted ? Dates.late : nil, version: 1
        ))
    }

    mutating func plantDeletion(_ id: String) { store(SyncDeletion(id: id, deletedAt: Dates.late)) }

    /// Everything that can be converted: all that an account has after years.
    mutating func plantMuch() throws {
        try plantFiles([40, 41, 42, 44])
        try plantNote(ID(1), "\u{FEFF}# Title\nbody", tags: ["Work", "home", "2026"], files: [Self.file(ID(40))], {
            ($0.color, $0.syntaxLanguage, $0.wordWrap) = ("red", "rust", false)
        }, pinned: true)
        try plantNote(ID(2), tags: ["one"], { ($0.contentHash, $0.hashChain) = (nil, nil) })
        try plantNote(ID(3), modified: Dates.late, deleted: true)
        // The server has lost 43, and nothing names 44
        try plantNote(ID(4), files: [Self.file(ID(41), "as it was.txt"), Self.file(ID(43))], {
            ($0.archived, $0.archivedAt, $0.locked, $0.lockedAt) = (true, Dates.early, true, Dates.early)
        })
        try plantVersion(of: ID(1), 1, files: [Self.file(ID(42))])
        try plantVersion(of: ID(1), 2)
        try plantVersion(of: ID(4), 1, hasHash: false)
        try plantVersion(of: ID(4), 2, key: ID(51))
        try plantSearch(ID(20))
        try plantSearch(ID(21), deleted: true)
        plantDeletion(ID(5))
    }

    /// What can't be converted, one of each kind.
    mutating func plantBad() throws {
        let broken = #"{"ciphertext":"bm90aGluZyB0aGF0IG9wZW5zLCB3aGF0ZXZlcg==","iv":"dHdlbHZlIGJ5dGVz"}"#
        try plantNote(ID(60), content: broken)
        try plantNote("my-note", "# Kept\n![f](attachment:my-file) ![g](attachment:\(ID(40)))", files: [Self.file("my-file"), Self.file(ID(40))])
        try plantNote(ID(61), "undated", created: "then", modified: "some day")
        try plantVersion(of: "my-note", 1)
        try plantVersion(of: ID(60), 1)
        plantFile("my-file", try Self.blob("mine"))
        plantFile(ID(62), Data("nothing".utf8))
    }

    /// What it's to become under these keys, worked out without the move.
    func expected(with keys: SyncKeys) throws -> OpenedAccount {
        var vault = FakeSealedServer.Vault()
        try move(into: &vault, with: SealedItems(key: ChangeVault.key, keys: keys), wrappedKey: "")
        return try OpenedAccount(vault, with: keys)
    }
}

// MARK: - The device

/// What was asked of a fake server.
typealias Request = ScriptedServer.Request

extension Request {
    var isStart: Bool { step == "POST v2/vault/next" }
    var isList: Bool { step == "GET v2/vault/next" }
    var isItems: Bool { step == "PUT v2/vault/next/items" }
    var isFile: Bool { step == "PUT v2/vault/next/blobs" }
    var isCommit: Bool { step == "POST v2/vault/next/commit" }
    var isEnd: Bool { step == "DELETE v2/vault/next" }
    /// It changes something at the server.
    var isSending: Bool { method != "GET" && !step.hasSuffix("sync/pull") }
}

extension String {
    /// Without the types around a value.
    fileprivate var said: String {
        replacing("Jottery.SealedSyncStop.", with: "").replacing(/^sync\((.*)\)$/) { String($0.1) }
    }
}

extension GiveUpResult {
    var said: String {
        switch self {
        case .gaveUp: "gaveUp"
        case .committed: "committed"
        case .syncIsRunning: "syncIsRunning"
        case .stopped(let stop): "stopped: \("\(stop)".said)"
        }
    }
}

extension MoveOutcome {
    /// In a word or two, to compare.
    var said: String {
        switch result {
        case .done(let join, let leftBehind, let mayHold):
            let isIn = switch join {
            case .joined(_, let passwordDiffers): passwordDiffers ? "joined, password differs" : "joined"
            case .needsPassword: "needsPassword"
            case .wrongPassword: "wrongPassword"
            case .stopped(let stop, _, _): "\(stop)".said
            default: "\(join)"
            }
            return "done: \(isIn)" + (leftBehind > 0 ? ", \(leftBehind) left" : "") + (mayHold ? ", old copies" : "")
        case .needsAgreement(let items): return "asks: \(items.map { "\($0.key.kind):\($0.key.id)" }.sorted().joined(separator: " "))"
        case .needsPassword: return "needsPassword"
        case .wrongPassword: return "wrongPassword"
        case .inProgress(let mover): return "inProgress: \(mover.device ?? "-")"
        case .takenOver(let mover): return "takenOver: \(mover.device ?? "-")"
        case .updateApp: return "updateApp"
        case .overQuota: return "overQuota"
        case .switchedOff: return "switchedOff"
        case .syncIsRunning: return "syncIsRunning"
        case .stopped(let stop, let mayBeDone): return "stopped: \("\(stop)".said)" + (mayBeDone ? ", may be done" : "")
        }
    }

    var asked: [LeftItem] { if case .needsAgreement(let items) = result { items } else { [] } }
    var agreements: Set<MoveAgreement> { Set(asked.map(\.agreement)) }
    /// What is asked about, by its name.
    func asked(_ kind: String, _ id: String) -> LeftItem? { asked.first { $0.key == ItemKey(kind: kind, id: id) } }
}

extension ScriptedServer.Reply {
    /// The same, with some of what it says changed. Nil if it's a refusal.
    func saying(_ change: (inout [String: Any]) -> Void) -> Self? {
        guard FakeSealedServer.isSuccess(self), case .parts(let status, let parts, let headers) = self,
              var body = try? JSONSerialization.jsonObject(with: Data(parts.joined())) as? [String: Any] else { return nil }
        change(&body)
        return (try? JSONSerialization.data(withJSONObject: body)).map { .parts(status, [$0], headers: headers) }
    }
}

extension SealedDevice {
    /// Connected to an account of version 1, which it has synced, with a vault that opens with `Quick.password`.
    static func toUpgrade(on server: FakeSealedServer = FakeSealedServer(), _ plant: (inout OldAccount) throws -> Void = { try $0.plantMuch() }) throws -> SealedDevice {
        let device = try SealedDevice(on: server, joined: false)
        try device.isLocked(with: Quick.password)
        try device.write { try $0.execute(sql: "UPDATE sync_metadata SET last_sync_at = ? WHERE id = 1", arguments: [Dates.early]) }
        var old = OldAccount()
        old.write(try device.oldKey(with: Quick.password))
        try plant(&old)
        server.vault(of: device.account) { [old] in ($0.state, $0.generation, $0.keyId, $0.old) = ("legacy", 0, "", old) }
        return device
    }

    /// In a sealed account with a little of everything, and not synced since.
    static func toReplace() throws -> SealedDevice {
        let device = try SealedDevice()
        try device.isLocked(with: Quick.password)
        try device.accountOpens(with: Quick.password)
        let sealed = device.items
        func files(_ numbers: Int...) -> [AttachmentRef] {
            numbers.map { AttachmentRef(id: ID($0), filename: try! ChangeVault.sealed("file \($0).txt"), mimeType: "text/plain", size: 6, data: ID($0)) }
        }
        let extra: BodyExtra = ["later": .array([.integer(1), .object(["field": .bool(true)])])]
        let first = try device.record(ID(1), "first", chain: ["now", "before"].map(hash))
        var body = try sealed.outgoing(first)
        guard case .note(var note)? = try body.item.open(with: sealed.keys) else { throw CancellationError() }
        note.extra = extra
        note.attachments = [40, 43].map { AttachmentBody(id: ID($0), filename: "file \($0).txt", mimeType: "text/plain", size: 6, extra: [:]) }
        body = try sealed.seal(.note(note), kind: .note, id: ID(1))
        device.server.plant(WireItem(body.item), in: device.account)
        try device.plant(ID(2), "binned", chain: [hash("bin")]) { ($0.deleted, $0.deletedAt) = (true, Dates.late) }
        try device.plant(version: "older", key: "\(ID(1)):4", of: ID(1))
        var version = NoteVersionRecord.from(try device.record(ID(1), "with a file", chain: [hash("old")]), reason: "sync")
        (version.versionKey, version.attachments) = ("\(ID(1)):3", try named(files(42)))
        device.server.plant(WireItem(try sealed.outgoing(version).item), in: device.account)
        try device.plantDeletion(ID(5), chain: ["gone", "was there"].map(hash))
        try device.plantDeletion(ID(22), kind: "search", chain: [hash("gone")])
        for n in [40, 42, 44] { try device.plantFile(n) }
        return device
    }

    /// In an account that is sealed.
    func plantFile(_ number: Int, _ text: String? = nil) throws {
        let blob = try items.keys.sealBlob(id: ID(number), Data((text ?? "file \(number)").utf8))
        server.vault(of: account) { $0.blobs[ID(number)] = blob }
    }

    /// The key of an account of version 1, as a device stores it on the server.
    func oldKey(with password: String, _ key: SymmetricKey = key) throws -> String {
        try CryptoService.serializeEncryptedJSON(CryptoService.wrapMasterKey(
            key.withUnsafeBytes { Data($0) },
            with: CryptoService.deriveKey(password: password, salt: Data(account.userId.utf8), iterations: CryptoService.wrappingIterations)
        ))
    }

    /// Not while a request is under way, but for a hook of it.
    func changeOld(_ change: (inout OldAccount) throws -> Void) rethrows {
        var old = oldAccount
        try change(&old)
        server.vault(of: account) { [old] in $0.old = old }
    }

    // MARK: - Moving

    func moves(_ options: MoveOptions) async -> MoveOutcome { await service.runMove(options) }

    func upgrades(
        _ password: String = Quick.password, agreed: Set<MoveAgreement> = [], copying: Bool = false, takingOver: Bool = false
    ) async -> MoveOutcome {
        await moves(MoveOptions(purpose: .upgrade, password: password, takeOver: takingOver, agreed: agreed, copyNotes: copying))
    }

    func replaces(_ password: String = Quick.password, with newPassword: String? = nil, agreed: Set<MoveAgreement> = []) async -> MoveOutcome {
        await moves(MoveOptions(purpose: .replaceKey(newPassword: newPassword), password: password, agreed: agreed))
    }

    /// Agree to whatever is asked about, for as long as there is something new.
    func agreeing(
        _ agreed: Set<MoveAgreement> = [], _ go: (Set<MoveAgreement>) async -> MoveOutcome
    ) async -> (outcome: MoveOutcome, agreed: Set<MoveAgreement>, copied: Set<String>) {
        var (agreed, copied) = (agreed, Set<String>())
        while true {
            let outcome = await go(agreed)
            copied.formUnion(outcome.copiedNoteIds)
            let all = agreed.union(outcome.agreements)
            if outcome.asked.isEmpty || all == agreed { return (outcome, agreed, copied) }
            agreed = all
        }
    }

    /// The account as everybody can read it who has this password.
    func opened(with password: String = Quick.password) async throws -> OpenedAccount {
        let vault = server.vault(of: account)
        let keys = try SyncKeys(syncKey: await SealedVaultService.unwrapSyncKey(
            vault.wrappedKey, password: password, userId: account.userId, generation: vault.generation
        ))
        #expect(keys.keyId == vault.keyId)
        return try OpenedAccount(vault, with: keys)
    }

    /// That `old` has become what it should, and that this device is in it with nothing of the move left.
    @discardableResult
    func hasMoved(
        from old: OldAccount, with password: String = Quick.password, at location: SourceLocation = #_sourceLocation
    ) async throws -> OpenedAccount {
        let moved = try await opened(with: password)
        let expected = try old.expected(with: moved.keys)
        for name in Set(moved.items.keys).union(expected.items.keys) where moved.items[name] != expected.items[name] {
            Issue.record("\(name) is \(String(describing: moved.items[name])) for \(String(describing: expected.items[name]))", sourceLocation: location)
        }
        #expect(moved.files == expected.files, sourceLocation: location)
        #expect(try moveRows() == 0, sourceLocation: location)
        #expect(try read { try SyncRepository.joining(in: $0)?.keyId } == moved.keys.keyId, sourceLocation: location)
        return moved
    }

    /// How much the move has stored here: itself, and what it read.
    func moveRows() throws -> Int {
        try read { try Int.fetchOne($0, sql: "SELECT (SELECT count(*) FROM sealed_move) + (SELECT count(*) FROM sealed_move_items)") ?? 0 }
    }

    var oldAccount: OldAccount { server.vault(of: account).old ?? OldAccount() }

    func count(_ isOne: (Request) -> Bool) -> Int { server.requests.count(where: isOne) }

    /// Do something once, before a request goes to the server.
    func once(before isOne: @escaping @Sendable (Request) -> Bool, _ act: @escaping @Sendable () throws -> FakeSealedServer.Reply?) {
        let isOver = OSAllocatedUnfairLock(initialState: false)
        server.change {
            $0.before = { request in
                guard isOne(request), !isOver.withLock({ let was = $0; $0 = true; return was }) else { return nil }
                do { return try act() } catch {
                    Issue.record(error)
                    return nil
                }
            }
        }
    }

    /// What is said to have been left out of a commit.
    static func absent(_ items: [(String, String)] = [], files: [String] = []) -> FakeSealedServer.Reply {
        struct Absent: Encodable { let items: [FakeSealedServer.CommitBody.Name], blobs: [String] }
        struct Body: Encodable { let error = "no", code = "copy_incomplete", absent: Absent }
        return FakeSealedServer.json(Body(absent: Absent(items: items.map { .init(kind: $0.0, id: $0.1) }, blobs: files)), status: 409)
    }

    /// Stopped just before the commit, with everything sent and remembered.
    func stopsHalfway(isolation: isolated (any Actor)? = #isolation, _ go: () async -> MoveOutcome, at location: SourceLocation = #_sourceLocation) async throws {
        once(before: \.isCommit) { FakeSealedServer.refuse(403) }
        #expect(await go().said == "stopped: disabled", sourceLocation: location)
        #expect(try moveRows() > 2, sourceLocation: location)
        isHonest()
    }

    var moveRecord: MoveRecord? { get throws { try sync.moveRecord() } }
    var pendingKeyId: String? { get throws { try read { try String.fetchOne($0, sql: "SELECT key_id FROM sealed_move") } } }

    /// The answers are its own again.
    func isHonest() { server.change { ($0.before, $0.after) = ({ _ in nil }, { _, _ in nil }) } }

    /// The commit goes through, and this device doesn't hear of it, nor of anything else.
    func losesTheReply(isolation: isolated (any Actor)? = #isolation, _ go: () async -> MoveOutcome, at location: SourceLocation = #_sourceLocation) async {
        let isCut = OSAllocatedUnfairLock(initialState: false)
        server.change {
            $0.before = { _ in isCut.withLock { $0 } ? .failure(.notConnectedToInternet) : nil }
            $0.after = { request, reply in
                guard request.isCommit, FakeSealedServer.isSuccess(reply) else { return nil }
                isCut.withLock { $0 = true }
                return .failure(.networkConnectionLost)
            }
        }
        let outcome = await go()
        #expect(outcome.said == "stopped: offline, may be done", sourceLocation: location)
        isHonest()
    }

    /// As the app does it, for both that the vault's password is of. `key` stays.
    func changesPassword(to password: String) throws {
        let keyData = Self.key.withUnsafeBytes { Data($0) }
        let rewrapped = try read { db -> SyncKeyRewrapped in
            var all = SyncKeyRewrapped(joining: try SyncRepository.joining(in: db))
            func wrap(_ syncKey: Data, _ generation: Int) throws -> String {
                try WrappedSyncKey.wrap(syncKey, password: password, userId: account.userId, generation: generation)
            }
            if let joining = all.joining, let syncKey = try SyncRepository.syncKey(key: Self.key, in: db) {
                all.wrapped = try wrap(syncKey, joining.generation)
            }
            if let pending = try SyncRepository.pendingKey(key: Self.key, in: db) {
                (all.pendingKeyId, all.wrappedPending) = (pending.keyId, try wrap(pending.syncKey, pending.generation))
            }
            return all
        }
        let repository = EncryptionRepository(db: db)
        try EnvelopeService.changePasswordLocal(
            encryptionRepo: repository, newPassword: password, masterKeyData: keyData, replacing: repository.get(), owing: rewrapped,
            sending: rewrapped.joining == nil && oldAccount.key != nil
                ? WaitingAccountKey(blob: try oldKey(with: password), connection: db.syncTurns.connection) : nil
        )
    }

    /// Whether this device takes the account's password for another than the vault's, and whether it owes the server one.
    func lockState() throws -> String {
        try read { db in
            let row = try #require(try Row.fetchOne(db, sql: "SELECT key_mark, owed_key FROM sealed_sync"))
            let (mark, owed): (String?, String?) = (row["key_mark"], row["owed_key"])
            return (mark ?? "the same") + (owed == nil ? "" : ", owed")
        }
    }
}
