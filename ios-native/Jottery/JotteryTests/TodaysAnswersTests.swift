import CryptoKit
import Foundation
import GRDB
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
}
