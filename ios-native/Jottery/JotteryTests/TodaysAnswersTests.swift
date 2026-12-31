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

    // MARK: - An account that was left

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

extension SealedDevice {
    /// Every row of the tables that a sync writes to.
    func everything() throws -> [String] {
        try read { db in
            try ["notes", "note_versions", "saved_searches", "attachments", "note_deletions", "note_sync_metadata", "sync_metadata"]
                .flatMap { table in try Row.fetchAll(db, sql: "SELECT * FROM \(table) ORDER BY 1, 2").map { "\(table) \($0)" } }
        }
    }
}
