import CryptoKit
import Foundation
import GRDB
import os
import Testing

@testable import Jottery

extension SealedDevice {
    typealias Push = @Sendable (SyncPushRequest) throws -> SyncPushResponse
    typealias Pull = @Sendable (SyncPullRequest) throws -> SyncPullResponse

    /// Have the server answer version 1's requests too, with nothing to say unless told.
    func answersToday(
        push: @escaping Push = { SealedDevice.accepting($0) }, pull: @escaping Pull = { _ in SealedDevice.page() }
    ) {
        server.change { state in
            state.before = { request in
                func answer<Asked: Decodable>(_ reply: (Asked) throws -> some Encodable) -> FakeSealedServer.Reply {
                    guard let asked = try? JSONDecoder().decode(Asked.self, from: request.body),
                          let reply = try? reply(asked) else { return .status(500) }
                    return FakeSealedServer.json(reply)
                }
                return switch request.name {
                case "v1/sync/push": answer(push)
                case "v1/sync/pull": answer(pull)
                default: nil
                }
            }
        }
    }

    static func accepting(_ request: SyncPushRequest, as number: Int = 1) -> SyncPushResponse {
        SyncPushResponse(
            accepted: request.notes.map { SyncAccepted(id: $0.id, serverVersion: number, syncedAt: "2026-06-01T12:00:00.000Z") },
            rejected: []
        )
    }

    static func page(notes: [SyncNote] = []) -> SyncPullResponse {
        SyncPullResponse(
            notes: notes, attachments: [], versions: [], syncedAt: "2026-06-01T12:00:00.000Z", hasMore: false, nextCursor: "1"
        )
    }

    /// A note as version 1 has it, with these hashes, newest first.
    func today(_ id: String, _ text: String, chain: [String]) throws -> SyncNote {
        let note = try record(id, text, chain: chain)
        return SyncNote(
            id: id, createdAt: note.createdAt, modifiedAt: note.modifiedAt, content: note.content, tags: [], attachments: [],
            pinned: false, archived: false, deleted: false, version: 1, wordWrap: true, syntaxLanguage: "markdown",
            contentHash: chain[0], parentHash: chain.dropFirst().first, hashChain: chain
        )
    }
}

/// What a device that hasn't joined does with the answers to today's sync.
@Suite(.lettingGo) struct TodaysAnswersTests {
    private let key = SealedDevice.key

    // MARK: - A push that is accepted

    /// The server keeps no version of a text by itself: this device has to say what it took.
    @Test func aTextThatWasPushedIsInHistoryThoughTheNoteWasEditedMeanwhile() async throws {
        let device = try SealedDevice(joined: false)
        let id = try device.note("first")
        try device.edit(id, "pushed")
        let hash = try #require(try device.stored(id)?.contentHash)
        device.answersToday(push: { request in
            if !request.notes.isEmpty { try device.edit(id, "typed meanwhile") }
            return SealedDevice.accepting(request, as: 7)
        })
        try await device.service.sync()

        let version = try #require(try device.history(id).first { $0.contentHash == hash })
        #expect(try ChangeVault.opened(version.content) == "pushed")
        #expect(version.versionKey == "\(id):7" && version.version == 7)
        #expect(try device.history(id).allSatisfy { try $0.isDeviceLocal || ChangeVault.opened($0.content) == "pushed" })
        #expect(try device.text(id) == "typed meanwhile" && device.stored(id)?.needsSync == true)

        // The next one takes the newer text, and sends the version of the first with it
        device.answersToday(push: { request in
            if !request.notes.isEmpty, !request.versions.contains(where: { $0.versionKey == "\(id):7" }) { throw CancellationError() }
            return SealedDevice.accepting(request, as: 8)
        })
        try await device.service.sync()
        #expect(try device.historyTexts(id) == ["first", "pushed", "typed meanwhile"] && device.stored(id)?.needsSync == false)
        #expect(try device.history(id).dropFirst().map(\.versionKey) == ["\(id):7", "\(id):8"])
    }

    /// Its history went with it.
    @Test func aNoteDeletedWhileItWasPushedGetsNoVersion() async throws {
        let device = try SealedDevice(joined: false)
        let id = try device.note("pushed")
        device.answersToday(push: { request in
            if !request.notes.isEmpty { try device.notes.permanentlyDelete(id: id) }
            return SealedDevice.accepting(request)
        })
        try await device.service.sync()
        #expect(try device.stored(id) == nil && device.history(id).isEmpty)
    }

    // MARK: - A conflict that can't be read

    private func rejection(of note: SyncNote) -> SyncRejected {
        SyncRejected(
            id: note.id, reason: "conflict", serverModifiedAt: note.modifiedAt, serverContent: note.content, serverTags: [],
            serverVersion: 3, serverAttachments: [], serverPinned: false, serverContentHash: note.contentHash,
            serverHashChain: note.hashChain
        )
    }

    enum Damage: CaseIterable { case foreign, side, all }

    /// The server's side is under a key that this vault doesn't have, or what is stored of the conflict
    /// doesn't open.
    @Test(arguments: Damage.allCases) func aConflictThatCannotBeReadCanBeSettledForMine(damage: Damage) async throws {
        let device = try SealedDevice(joined: false)
        let id = try device.note("mine")
        let foreign = try TestCiphertext.foreign()
        device.answersToday(push: { request in
            guard !request.notes.isEmpty else { return SealedDevice.accepting(request) }
            var theirs = try device.today(id, "theirs", chain: ["theirs"])
            if damage == .foreign { theirs = theirs.with(content: foreign) }
            return SyncPushResponse(accepted: [], rejected: [rejection(of: theirs)])
        })
        try await device.service.sync()
        if damage != .foreign { try device.spoilConflict(id, damage == .all) }

        let reopened = device.reopened()
        let shown = try #require(await reopened.service.pendingConflicts.first)
        #expect(shown.serverUnreadable && shown.localContent == "mine" && shown.serverContent.isEmpty)
        #expect(try await reopened.service.resolveConflict(noteId: id, strategy: .keepLocal, shown: shown))
        #expect(try reopened.conflict(id) == nil && reopened.text(id) == "mine")
        #expect(try reopened.stored(id)?.parentHash == "theirs" && reopened.stored(id)?.needsSync == true)
    }

    /// The note is pushed again with every sync, and the server's answer can be one that opens.
    @Test func aConflictThatCannotBeReadGetsASideThatCan() async throws {
        let device = try SealedDevice(joined: false)
        let id = try device.note("mine")
        device.answersToday(push: { request in
            guard !request.notes.isEmpty else { return SealedDevice.accepting(request) }
            return SyncPushResponse(accepted: [], rejected: [rejection(of: try device.today(id, "theirs", chain: ["theirs"]))])
        })
        try await device.service.sync()
        try device.spoilConflict(id, true)
        let reopened = device.reopened()
        #expect(await reopened.service.pendingConflicts.first?.serverUnreadable == true)
        try await reopened.service.sync()
        #expect(await reopened.service.pendingConflicts.map(\.serverContent) == ["theirs"])
        #expect(try reopened.conflict(id)?.serverContent == "theirs")
    }

    // MARK: - An account that was left

    /// Web drops a hash that isn't standard base64, in the released client too, and then can only go by the dates. About half
    /// of the tokens in the other alphabet have a `-` or a `_`.
    @Test("Notes from a sealed account lose their hashes for other clients, once this device syncs with an account of version 1")
    func whatASealedAccountLeaves() async throws {
        var device = try SealedDevice()
        for number in 1...20 {
            let id = try device.note("first \(number)")
            try device.edit(id, "second")
        }
        try device.sync.clearAccount()
        try device.sync.beginAccount(userId: MadeUp.otherUserId)
        device = device.reopened()
        let sent = OSAllocatedUnfairLock(initialState: [String]())
        device.answersToday(push: { request in
            sent.withLock { $0 += request.notes.flatMap { [$0.contentHash ?? "none"] + ($0.hashChain ?? []) } }
            return SealedDevice.accepting(request)
        })
        try await device.service.sync()
        let hashes = sent.withLock { $0 }
        #expect(Set(hashes).count == 40)
        let dropped = try hashes.filter { try /[A-Za-z0-9+\/]{16,128}={0,2}/.wholeMatch(in: $0) == nil }
        #expect(dropped.isEmpty)
    }

    enum Answer: CaseIterable { case accepted, rejected, deleted, search, pulled }

    /// The app lets go of a sync that still waits for its answer. That is about notes of an account
    /// that this device isn't in any more, and the next one can be another's.
    @Test(arguments: Answer.allCases) func aPageThatComesAfterDisconnectingIsNotStored(_ answer: Answer) async throws {
        let device = try SealedDevice(joined: false)
        let (id, theirs) = (try device.note("mine"), UUID().uuidString.lowercased())
        try device.search("mine")
        let gone = try device.note("gone")
        let left = Left()
        /// Leaves, and says what the vault is like then.
        let leave: @Sendable () throws -> Void = {
            try device.sync.clearAccount()
            try device.notes.permanentlyDelete(id: gone)
            left.set(try device.everything(), after: device.server.requests.count)
        }
        device.answersToday(push: { request in
            let isIt = switch answer {
            case .accepted, .rejected, .deleted: !request.notes.isEmpty
            case .search: request.savedSearches != nil
            case .pulled: false
            }
            if isIt { try leave() }
            var response = SealedDevice.accepting(request)
            guard isIt, answer == .rejected || answer == .deleted else { return response }
            let note = try device.today(id, "theirs", chain: ["theirs"])
            response = SyncPushResponse(
                accepted: [], rejected: answer == .deleted ? [] : [SyncRejected(
                    id: id, reason: "conflict", serverModifiedAt: note.modifiedAt, serverContent: note.content, serverTags: [],
                    serverVersion: 3, serverAttachments: [], serverPinned: false
                )],
                skippedDeleted: answer == .deleted ? [id] : nil
            )
            return response
        }, pull: { _ in
            guard answer == .pulled else { return SealedDevice.page() }
            try leave()
            var page = SealedDevice.page(notes: [try device.today(theirs, "theirs", chain: ["theirs"])])
            page.deletions = [SyncDeletion(id: id, deletedAt: "2030-01-01T00:00:00.000Z")]
            page.attachments = [SyncAttachment(id: theirs, data: Data("file".utf8).base64EncodedString())]
            page.hasMore = true
            return page
        })
        _ = try? await device.service.sync()

        let (before, count) = try #require(left.value)
        #expect(try device.everything() == before)
        #expect(device.server.requests.count == count)
        #expect(await device.service.pendingConflicts.isEmpty)
    }

    /// What a vault was like when its account was left, and how many requests there had been.
    private final class Left: Sendable {
        private let held = OSAllocatedUnfairLock<(rows: [String], requests: Int)?>(initialState: nil)
        var value: (rows: [String], requests: Int)? { held.withLock { $0 } }
        func set(_ rows: [String], after requests: Int) { held.withLock { $0 = (rows, requests) } }
    }
}

extension SyncNote {
    func with(content: String) -> SyncNote {
        SyncNote(
            id: id, createdAt: createdAt, modifiedAt: modifiedAt, content: content, tags: tags, attachments: attachments,
            pinned: pinned, archived: archived, deleted: deleted, version: version, contentHash: contentHash, hashChain: hashChain
        )
    }
}

extension SealedDevice {
    /// Make a stored conflict one that can't be read, or only its other side.
    func spoilConflict(_ id: String, _ isAll: Bool) throws {
        var conflict = try #require(try conflict(id))
        conflict.serverEncryptedContent = try TestCiphertext.foreign()
        let data = isAll ? "damaged" : try ConflictRepository.sealed(conflict, key: Self.key)
        try write { try $0.execute(sql: "UPDATE note_sync_metadata SET conflict_data = ? WHERE note_id = ?", arguments: [data, id]) }
    }

    /// Every row of the tables that a sync writes to.
    func everything() throws -> [String] {
        try read { db in
            try ["notes", "note_versions", "saved_searches", "attachments", "note_deletions", "note_sync_metadata", "sync_metadata"]
                .flatMap { table in try Row.fetchAll(db, sql: "SELECT * FROM \(table) ORDER BY 1, 2").map { "\(table) \($0)" } }
        }
    }
}
