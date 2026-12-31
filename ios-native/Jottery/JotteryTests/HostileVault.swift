import CryptoKit
import Foundation
import GRDB
import os
import Testing

@testable import Jottery

/// A vault and a server with something of each kind that a hostile server could spoil, and what
/// has to be true of them whatever it does. Every text, tag and name in it has `mark` in it, so that
/// one that gets out can be found wherever it went.
struct HostileVault: Sendable {
    static let mark = "zq-mark-7"

    enum Name: String, CaseIterable, Sendable {
        /// In step, with a file, a colour and a pin.
        case clean
        /// With an edit that the server hasn't got.
        case edited
        case binned
        /// In the bin, as another device deleted it.
        case held
        /// Changed on both sides, which the user is still to settle.
        case conflict
        /// Deleted for good here, which the server hasn't heard.
        case deleted
        /// Deleted by another device, which then took that back.
        case undone
        /// In step, but for one version that is still to go up.
        case history
        /// Being typed in, and not saved.
        case typing
        /// Only here, with a file.
        case fresh
        /// There are news of these on the server: a change, a note with a version, and the file that a
        /// note here still lacks.
        case changedThere, newThere, awaiting

        var id: String {
            let number = 101 + Self.allCases.firstIndex(of: self)!
            return "00000000-0000-4000-8000-000000000\(number)"
        }
    }

    /// Typed into the open editor, until a sync has it saved.
    final class Typing: Sendable {
        private let isSaved = OSAllocatedUnfairLock(initialState: false)
        fileprivate func begins() -> Bool { isSaved.withLock { defer { $0 = true }; return !$0 } }
    }

    let mine: SealedDevice
    /// Genuine items that the server had earlier.
    let old: [Name: WireItem]
    let oldSearch, undoneDeletion: WireItem
    let search, searchThere, versionThere, unsentVersion: String
    /// Files: one that both sides have, one that is only here, and one that is only there.
    let here, fresh, awaited: AttachmentRef
    /// As it was when the server turned hostile.
    let before: VaultLook
    /// All that anybody wrote, on any device.
    let written: Set<VaultLook.Content>
    let typing = Typing()
    fileprivate let requestsBefore: Int

    var server: FakeSealedServer { mine.server }
    /// Since the server turned hostile.
    var requests: ArraySlice<FakeSealedServer.Request> { server.requests.dropFirst(requestsBefore) }

    func there(_ kind: String, _ id: String) -> WireItem { server.held(kind, id, in: mine.account)! }
    func there(_ name: Name) -> WireItem { there("note", name.id) }

    static func marked(_ text: String) -> String { "\(text) \(mark)" }

    /// By two devices, as it would come about.
    init() async throws {
        let mine = try SealedDevice(), marked = Self.marked, key = SealedDevice.key
        func edit(_ name: Name, _ text: String, on device: SealedDevice) throws { try device.edit(name.id, marked(text)) }
        func file(_ name: String, on device: SealedDevice) throws -> AttachmentRef { try device.file(marked(name)) }
        func held(_ kind: String, _ id: String) -> WireItem { mine.server.held(kind, id, in: mine.account)! }

        // What both have, and what the server had before that
        here = try file("here", on: mine)
        for name in [Name.clean, .edited, .binned, .held, .conflict, .deleted, .undone, .history, .typing, .changedThere] {
            _ = try mine.notes.create(
                id: name.id, content: marked("\(name) at first"), tags: [marked("tag of \(name)")],
                attachments: name == .clean ? [here] : [], key: key
            )
        }
        search = try mine.searches.create(name: marked("search at first"), query: marked("query"), key: key).id
        try await mine.synced()
        let other = try mine.another()
        try await other.synced()
        old = Dictionary(uniqueKeysWithValues: [Name.clean, .edited, .binned, .held, .conflict, .deleted].map { ($0, held("note", $0.id)) })
        oldSearch = held("search", search)

        for name in [Name.clean, .held, .history] { try edit(name, "\(name)", on: mine) }
        var clean = try #require(try mine.notes.get(id: Name.clean.id, key: key))
        clean.color = "red"
        try mine.notes.update(clean, key: key)
        try mine.notes.togglePin(id: Name.clean.id, key: key)
        try mine.searches.update(id: search, name: marked("search"), query: marked("query"), key: key)
        try mine.notes.softDelete(id: Name.binned.id, key: key)
        try await mine.synced()
        try await other.synced()

        // A deletion that is held here, one that is taken back, a conflict, and a note without its file
        try edit(.undone, "undone and back", on: mine)
        try other.notes.permanentlyDelete(id: Name.held.id, key: key)
        try other.notes.permanentlyDelete(id: Name.undone.id, key: key)
        try edit(.conflict, "conflict there", on: other)
        awaited = try file("awaited", on: other)
        _ = try other.notes.create(id: Name.awaiting.id, content: marked("awaiting"), tags: [], attachments: [awaited], key: key)
        try await other.synced()
        undoneDeletion = held("note", Name.undone.id)
        let blobId = awaited.id
        let blob = mine.server.vault(of: mine.account) { $0.blobs.removeValue(forKey: blobId) }
        try edit(.conflict, "conflict here", on: mine)
        try await mine.synced()
        try await other.synced()

        // What is on the server and not here, and the other way round
        mine.server.vault(of: mine.account) { $0.blobs[blobId] = blob }
        mine.server.plant(held("note", Name.awaiting.id), in: mine.account)
        try edit(.changedThere, "changed there", on: other)
        _ = try other.notes.create(id: Name.newThere.id, content: marked("older there"), tags: [marked("new")], key: key)
        try await other.synced()
        try edit(.newThere, "new there", on: other)
        searchThere = try other.searches.create(name: marked("search there"), query: marked("query"), key: key).id
        try await other.synced()
        versionThere = try #require(try other.history(Name.newThere.id).first {
            try ChangeVault.opened($0.content) == marked("older there")
        }).versionKey

        try edit(.edited, "edited", on: mine)
        fresh = try file("fresh", on: mine)
        _ = try mine.notes.create(
            id: Name.fresh.id, content: marked("fresh"), tags: [marked("tag")], attachments: [fresh], key: key
        )
        try mine.notes.permanentlyDelete(id: Name.deleted.id, key: key)
        var unsent = NoteVersionRecord.from(try #require(try mine.stored(Name.history.id)), reason: "pre-restore")
        (unsent.versionKey, unsent.contentHash) = (UUID().uuidString.lowercased(), SyncKeys.newToken())
        unsent.content = try ChangeVault.sealed(marked("still to go up"))
        unsentVersion = unsent.versionKey
        try mine.versions.insertIfAbsent(unsent)
        try mine.searches.update(id: search, name: marked("search changed"), query: marked("query"), key: key)

        // The editor saves what is typed over what it showed
        let shown = NoteEditorFields(note: try #require(try mine.notes.get(id: Name.typing.id, key: key)))
        var typed = shown
        typed.content = marked("typed and not saved")
        mine.around.state.withLock { [typing, typed] around in
            around.typing = {
                guard typing.begins(), let latest = try? mine.notes.get(id: Name.typing.id, key: key) else { return }
                try? mine.notes.update(typed.applied(to: latest), over: .fields(shown), isTyped: true, key: key)
            }
        }

        before = try VaultLook(mine)
        let there = try VaultLook(other)
        var written = Set<VaultLook.Content>()
        var notes = Array(before.notes.values) + there.notes.values
        notes.append(notes.first { $0.id == Name.typing.id }!)
        notes[notes.count - 1].content = typed.content
        for note in notes { written.formUnion([.note(note), .version(note.asVersion)]) }
        for look in [before, there] {
            written.formUnion(look.versions.values.map { .version($0) } + look.searches.values.map { .search($0) })
        }
        for item in mine.server.vault(of: mine.account).inOrder.map(\.item) + old.values {
            written.insert(try Self.opened(item))
        }
        written.insert(.deletion(Name.deleted.id))
        (self.mine, self.written, requestsBefore) = (mine, written, mine.server.requests.count)
    }

    static func opened(_ item: WireItem) throws -> VaultLook.Content {
        VaultLook.Content(try #require(try item.sealed.open(with: ChangeVault.syncKeys)), id: item.id)
    }

    // MARK: - What has to be true

    /// Every text, tag, name, flag, version and file is still where it was, and the editor's text
    /// where it was typed, or still to be saved.
    func expectNothingLost(_ comment: Comment? = nil, at location: SourceLocation = #_sourceLocation) throws {
        let now = try VaultLook(mine)
        for (id, note) in before.notes {
            // The other device's change to this may have come
            if id == Name.changedThere.id, now.notes[id]?.content == Self.marked("changed there") { continue }
            var typed = note
            typed.content = Self.marked("typed and not saved")
            let isThere = now.notes[id] == note || id == Name.typing.id && now.notes[id] == typed
            let name = Name.allCases.first { $0.id == id }!
            #expect(isThere, "\(name) is \(now.notes[id].map { "\($0)" } ?? "gone") \(comment ?? "")", sourceLocation: location)
        }
        #expect(now.notes[Name.deleted.id] == nil, comment, sourceLocation: location)
        for (key, version) in before.versions where key != unsentVersion || now.versions[key] != nil {
            #expect(now.versions[key] == version, comment, sourceLocation: location)
        }
        #expect(now.versions.values.contains(before.versions[unsentVersion]!), comment, sourceLocation: location)
        for (id, search) in before.searches { #expect(now.searches[id] == search, comment, sourceLocation: location) }
        for (id, file) in before.files { #expect(now.files[id] == file, comment, sourceLocation: location) }
        #expect(before.deletions.isSubset(of: now.deletions), comment, sourceLocation: location)
        #expect(now.conflicts == before.conflicts, comment, sourceLocation: location)
    }

    /// All that went up opens, under its own name, to what somebody wrote.
    func expectOnlyWrittenSent(at location: SourceLocation = #_sourceLocation) throws {
        let files = Set(try VaultLook(mine).files.values)
        for request in requests {
            for item in request.pushed {
                let sent = try Self.opened(item)
                #expect(written.contains(sent), "nobody wrote \(sent)", sourceLocation: location)
                #expect(item.gone == (item.id == Name.deleted.id), sourceLocation: location)
            }
            if request.method == "PUT" {
                let file = try ChangeVault.syncKeys.openBlob(id: request.route[2], request.body)
                #expect(files.contains(String(decoding: file, as: UTF8.self)), sourceLocation: location)
            }
        }
    }

    /// No text, tag, name or key is in what the sync said, logged, sent as it is, or stored.
    func expectNoSecretOut(
        _ outcome: SealedSyncOutcome, logged: [String], at location: SourceLocation = #_sourceLocation
    ) throws {
        var said = ""
        dump(outcome, to: &said)
        for error in [outcome.stop as (any Error)?, outcome.failure].compactMap({ $0 }) {
            said += " \(error) \(String(reflecting: error)) \(error.localizedDescription)"
        }
        #expect(!said.contains(mine.account.apiKey) && !logged.contains { $0.contains(mine.account.apiKey) }, sourceLocation: location)
        for request in requests { said += " \(request.url) \(request.headers) \(String(decoding: request.body, as: UTF8.self))" }
        let syncKey = ChangeVault.syncKey
        // As it's on the disk
        let path = mine.db.dbPool.path
        let stored = try [path, path + "-wal"].filter(FileManager.default.fileExists).map { try Data(contentsOf: URL(filePath: $0)) }
        for secret in [Self.mark, syncKey.base64EncodedString()] {
            #expect(!said.contains(secret), sourceLocation: location)
            #expect(!logged.contains { $0.contains(secret) }, sourceLocation: location)
            #expect(!stored.contains { $0.range(of: Data(secret.utf8)) != nil }, sourceLocation: location)
        }
        #expect(!stored.contains { $0.range(of: syncKey) != nil }, sourceLocation: location)
    }

    /// What both sides have in the end, which is the same in every run.
    struct End: Equatable {
        var here: VaultLook
        /// Of the versions, which have other ids each time, and those that this device keeps to itself.
        var versions, versionsThere: [VaultLook.Version: Int]
        var there: Set<VaultLook.Content>
        var filesThere: Set<String>
        var unsent: Set<String>
        var setAside: Set<String>
    }

    func end() throws -> End {
        var here = try VaultLook(mine)
        let all = server.vault(of: mine.account)
        var (versions, there) = ([VaultLook.Version: Int](), Set<VaultLook.Content>())
        for item in all.inOrder.map(\.item) {
            let content = try Self.opened(item)
            if case .version(let version) = content { versions[version, default: 0] += 1 } else { there.insert(anonymous(content)) }
        }
        let versionsHere = here.versions.values.reduce(into: [:]) { $0[$1, default: 0] += 1 }
        let names = [self.here.id: "here", fresh.id: "fresh", awaited.id: "awaited"]
        here.versions = [:]
        here.files = Dictionary(uniqueKeysWithValues: here.files.map { (names[$0] ?? $0, $1) })
        here.searches = Dictionary(uniqueKeysWithValues: here.searches.map { (anonymous($0), anonymous($1)) })
        let unsent = try mine.read { db in
            Set(try NoteRecord.fetchAll(db).filter { $0.isMarkedUnsent }.map(\.id)
                + SavedSearchRepository.SavedSearchRecord.fetchAll(db).filter { $0.isMarkedUnsent }.map(\.id)
                + DeletionRecord.fetchAll(db).filter { !$0.sent }.map(\.id))
        }
        return End(
            here: here, versions: versionsHere, versionsThere: versions, there: there,
            filesThere: Set(all.blobs.keys.map { names[$0] ?? $0 }), unsent: unsent,
            setAside: Set(try mine.sync.unverifiedItems().map { "\($0.kind) \($0.id)" }
                + mine.sync.heldBackItems().map { "\($0.kind) \($0.id)" })
        )
    }

    /// Without the ids that differ from run to run.
    private func anonymous(_ id: String) -> String { id == search ? "search" : id == searchThere ? "searchThere" : id }
    private func anonymous(_ one: VaultLook.Search) -> VaultLook.Search {
        VaultLook.Search(id: anonymous(one.id), name: one.name, query: one.query)
    }
    private func anonymous(_ content: VaultLook.Content) -> VaultLook.Content {
        if case .search(let one) = content { .search(anonymous(one)) } else { content }
    }
}
