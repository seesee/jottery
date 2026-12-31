import CryptoKit
import Foundation
import GRDB
import Testing

@testable import Jottery

/// The files of a sealed account, which go and come by themselves.
@Suite(.lettingGo) struct SealedSyncFileTests {
    private let key = SealedDevice.key

    private func refs(_ id: String, on device: SealedDevice) throws -> [AttachmentRef] {
        SyncService.decodeAttachments(try #require(try device.stored(id)).attachments)
    }

    private func set(_ refs: [AttachmentRef], on id: String, _ device: SealedDevice) throws {
        let json = String(decoding: try JSONEncoder().encode(refs), as: UTF8.self)
        try device.write { db in
            try device.notes.recordChange(id: id, key: key, in: db) { note, _ in note.attachments = json }
        }
    }

    private func puts(of id: String, _ device: SealedDevice) -> Int {
        device.server.requests.count { $0.method == "PUT" && $0.path.contains(id) }
    }

    private func gets(of id: String, _ device: SealedDevice) -> Int {
        device.server.requests.count { $0.method == "GET" && $0.path.contains(id) }
    }

    /// A file is kept under `data`, but its name on the server is its `id`.
    @Test func aFileGoesByItsIdWhereverItIsKept() async throws {
        let device = try SealedDevice()
        let kept = try device.file("a file")
        let ref = AttachmentRef(id: UUID().uuidString.lowercased(), filename: kept.filename, mimeType: kept.mimeType, size: kept.size, data: kept.data)
        let id = try device.note("text", files: [ref])
        try await device.synced()
        #expect(Set(device.server.vault(of: device.account).blobs.keys) == [ref.id])
        #expect(try device.files.getBlobToUpload(id: kept.data) == nil)

        let other = try device.another()
        try await other.synced()
        #expect(try other.fileText(refs(id, on: other)[0]) == "a file")
        // It isn't fetched again, nor sent
        let requests = try await other.requests { try await other.synced() }
        #expect(!requests.contains { $0.contains("blobs") })
    }

    @Test func theFilesOfOldVersionsGoToo() async throws {
        let device = try SealedDevice()
        let file = try device.file("a file")
        let id = try device.note("text", files: [file])
        try device.write { try VersionRepository.createVersion(from: NoteRecord.fetchOne($0, key: id)!, reason: "sync", key: key, in: $0) }
        try set([], on: id, device)
        try await device.synced()
        #expect(device.server.vault(of: device.account).blobs[file.id] != nil)
    }

    // MARK: - Files the server lacks

    /// It was thought to be there, but the server has lost it.
    @Test func aFileThatTheServerNamesAsMissingIsSent() async throws {
        let device = try SealedDevice()
        let file = try device.file("a file")
        let id = try device.note("text", files: [file])
        try await device.synced()
        device.server.vault(of: device.account) { $0.blobs = [:] }
        try device.edit(id, "changed")
        try await device.synced()
        #expect(device.server.vault(of: device.account).blobs[file.id] != nil && puts(of: file.id, device) == 2)
        #expect(try device.stored(id)?.needsSync == false)
    }

    /// The app closed after the push was taken and before the file went.
    @Test func aMissingFileIsNotForgotten() async throws {
        let device = try SealedDevice()
        let file = try device.file("a file")
        let id = try device.note("text", files: [file])
        try await device.synced()
        device.server.vault(of: device.account) { $0.blobs = [:] }
        try device.edit(id, "changed")
        device.server.change { $0.before = { $0.method == "PUT" ? .failure(.networkConnectionLost) : nil } }
        try await device.syncing()
        device.server.change { $0.before = { _ in nil } }
        try await device.reopened().synced()
        #expect(device.server.vault(of: device.account).blobs[file.id] != nil)
    }

    @Test func aFileThatNobodyHasIsAskedForOnce() async throws {
        let device = try SealedDevice()
        let file = AttachmentRef(id: UUID().uuidString.lowercased(), filename: try ChangeVault.sealed("lost.txt"), mimeType: "text/plain", size: 4, data: "elsewhere")
        let id = try device.note("text", files: [file])
        for _ in 0..<3 {
            #expect(try await device.synced().lackingFiles == [id: [file.id]])
        }
        #expect(gets(of: file.id, device) == 1)

        // Its arrival is told by the note coming again
        device.server.vault(of: device.account) { $0.blobs[file.id] = try? device.items.keys.sealBlob(id: file.id, Data("late".utf8)) }
        let held = try #require(device.server.held("note", id, in: device.account))
        device.server.plant(held, in: device.account)
        #expect(try await device.synced().lackingFiles.isEmpty)
        #expect(try device.fileText(file) == "late")
    }

    /// The answer to a push has room for 1,000. The item isn't taken to be done before all have been said.
    @Test func moreMissingFilesThanAnAnswerHasRoomFor() async throws {
        let device = try SealedDevice()
        let names = try ChangeVault.sealed("lost.txt")
        let lost = (0..<1_100).map { _ in
            AttachmentRef(id: UUID().uuidString.lowercased(), filename: names, mimeType: "text/plain", size: 4, data: "elsewhere")
        }
        let mine = try device.file("mine")
        let id = try device.note("text", files: lost + [mine])
        device.server.change { $0.before = { request in
            // Only the pushes matter here
            request.method == "GET" && request.name == "v2/blobs" ? FakeSealedServer.refuse(404, nil) : nil
        } }
        try await device.synced()
        device.server.vault(of: device.account) { $0.blobs = [:] }
        try device.edit(id, "changed")
        for _ in 0..<2 { try await device.synced() }
        #expect(try device.stored(id)?.needsSync == false && device.textOnServer(id) == "changed")
    }

    // MARK: - Files that aren't taken

    @Test func aFileThatIsTooLargeStopsNothingElse() async throws {
        let device = try SealedDevice()
        let (large, small) = (try device.file("large"), try device.file("small"))
        let id = try device.note("text", files: [large, small])
        device.server.change { $0.before = { $0.method == "PUT" && $0.path.contains(large.id) ? FakeSealedServer.refuse(413) : nil } }
        let outcome = try await device.synced()
        #expect(outcome.heldBack.map(\.id) == [large.id] && outcome.heldBack.first?.reason == "tooLarge")
        #expect(try device.textOnServer(id) == "text" && device.stored(id)?.needsSync == false)
        #expect(device.server.vault(of: device.account).blobs[small.id] != nil)
        #expect(await device.service.tooLarge == TooLargeToSync(attachments: ["large.txt"]))

        try await device.synced()
        #expect(puts(of: large.id, device) == 1)
        device.clock.pass(days: 1.1)
        device.server.change { $0.before = { _ in nil } }
        #expect(try await device.synced().heldBack.isEmpty)
        #expect(device.server.vault(of: device.account).blobs[large.id] != nil)
        #expect(await device.service.tooLarge == nil)
    }

    /// The server may have closed the connection on a file that is far too large.
    @Test func aFileThatLosesTheConnectionThreeTimesIsHeldBack() async throws {
        let device = try SealedDevice()
        let file = try device.file("large")
        let id = try device.note("text", files: [file])
        let losesIt: @Sendable (FakeSealedServer.Request) -> FakeSealedServer.Reply? = {
            $0.method == "PUT" ? .failure(.networkConnectionLost) : nil
        }
        device.server.change { $0.before = losesIt }
        // Counted across the closing of the app
        for _ in 0..<2 { #expect(try await device.reopened().syncing().stop == .connectionLost) }
        let outcome = try await device.reopened().syncing()
        #expect(outcome.heldBack.map(\.reason) == ["connectionLost"])
        #expect(try device.textOnServer(id) == "text")
    }

    @Test func aFileThatCannotBeReadHereIsHeldBack() async throws {
        let device = try SealedDevice()
        let file = try device.file("a file")
        let id = try device.note("text", files: [file])
        try device.files.updateBlobData(id: file.data, data: Data("not encrypted".utf8))
        let outcome = try await device.synced()
        #expect(outcome.heldBack.map(\.reason) == ["unreadable"] && puts(of: file.id, device) == 0)
        #expect(try device.textOnServer(id) == "text")
    }

    /// The server takes the note, so it's the file that is bad.
    @Test func aFileThatIsCalledBad() async throws {
        let device = try SealedDevice()
        let file = try device.file("a file")
        try device.note("text", files: [file])
        device.server.change { $0.before = { $0.method == "PUT" ? FakeSealedServer.refuse(400) : nil } }
        #expect(try await device.synced().heldBack.map(\.reason) == ["badRequest"])
    }

    // MARK: - Files that aren't what they should be

    @Test func aFileThatDoesNotOpenIsNotStored() async throws {
        let device = try SealedDevice()
        let file = try device.file("a file")
        let id = try device.note("text", files: [file])
        try await device.synced()
        device.server.vault(of: device.account) { $0.blobs[file.id] = Data(count: 100) }
        let other = try device.another()
        for _ in 0..<2 {
            let outcome = try await other.synced()
            #expect(outcome.unverified.map(\.kind) == ["file"] && outcome.lackingFiles == [id: [file.id]])
        }
        #expect(gets(of: file.id, other) == 1)
        #expect(try other.files.listBlobIds().isEmpty)
    }

    /// The user took it off the note while it was being fetched.
    @Test func aFileThatNothingNamesAnyMoreIsNotStored() async throws {
        let device = try SealedDevice()
        let file = try device.file("a file")
        let id = try device.note("text", files: [file])
        try await device.synced()
        let other = try device.another()
        other.server.change { $0.after = { request, _ in
            if request.method == "GET", request.path.contains(file.id) {
                try? other.write { db in
                    try db.execute(sql: "UPDATE notes SET attachments = '[]' WHERE id = ?", arguments: [id])
                    try db.execute(sql: "UPDATE note_versions SET attachments = '[]'")
                }
            }
            return nil
        } }
        try await other.synced()
        #expect(try other.files.listBlobIds().isEmpty)
    }

    /// What waits for the user, and what another device has deleted, isn't sent, and nor are its files.
    @Test func theFilesOfANoteThatIsNotSentStayHere() async throws {
        let device = try SealedDevice()
        let id = try device.note("first")
        try await device.synced()
        let other = try device.another()
        try await other.synced()
        try other.edit(id, "theirs")
        try await other.synced()
        try device.edit(id, "mine")
        try await device.synced()
        #expect(try device.conflict(id) != nil)
        let file = try device.file("a file")
        try set([file], on: id, device)
        try await device.synced()
        #expect(puts(of: file.id, device) == 0)
    }

    /// The version can go to other devices, and then somebody deletes the note, and with it the only copy.
    @Test func aVersionOfANoteThatWaitsTakesItsFileAlong() async throws {
        let device = try SealedDevice()
        let id = try device.note("first")
        try await device.synced()
        let other = try device.another()
        try await other.synced()
        try other.edit(id, "theirs")
        try await other.synced()
        try device.edit(id, "mine")
        try await device.synced()
        let file = try device.file("a file")
        try set([file], on: id, device)
        try device.write { try VersionRepository.createVersion(from: NoteRecord.fetchOne($0, key: id)!, reason: "sync", key: key, in: $0) }
        try set([], on: id, device)
        #expect(try device.conflict(id) != nil)
        // It doesn't fit, which doesn't keep the version back
        device.server.change { $0.before = { $0.method == "PUT" ? FakeSealedServer.refuse(413) : nil } }
        #expect(try await device.synced().heldBack.map(\.id) == [file.id])
        #expect(try device.history(id).allSatisfy(\.sent))
        device.server.change { $0.before = { _ in nil } }
        device.clock.pass(days: 1.1)
        try await device.synced()
        #expect(device.server.vault(of: device.account).blobs[file.id] != nil)
    }

    /// Nor do the versions go then, until the user has chosen.
    @Test func theFilesOfVersionsWaitWhileTheOtherSideIsADeletion() async throws {
        let device = try SealedDevice()
        let id = try device.note("first")
        try await device.synced()
        let other = try device.another()
        try await other.synced()
        try other.edit(id, "theirs")
        try await other.synced()
        try device.edit(id, "mine")
        try await device.synced()
        try other.notes.permanentlyDelete(id: id, key: key)
        try await other.synced()
        try await device.synced()
        #expect(try device.conflict(id)?.serverDeletedForGoodAt != nil)
        let file = try device.file("a file")
        try set([file], on: id, device)
        try device.write { try VersionRepository.createVersion(from: NoteRecord.fetchOne($0, key: id)!, reason: "sync", key: key, in: $0) }
        try set([], on: id, device)
        try await device.synced()
        #expect(puts(of: file.id, device) == 0)
        #expect(try device.fileText(file) == "a file")
        _ = try await device.service.resolveConflict(noteId: id, strategy: .keepLocal)
        try await device.synced()
        #expect(device.server.vault(of: device.account).blobs[file.id] != nil)
    }

    // MARK: - Files that nothing names any more

    private func plant(_ id: String, _ text: String, _ files: [AttachmentRef], _ chain: [String], from device: SealedDevice) throws {
        let json = String(decoding: try JSONEncoder().encode(files), as: UTF8.self)
        try device.plant(id, text, chain: chain) { $0.attachments = json }
        for file in files {
            let sealed = try device.items.keys.sealBlob(id: file.id, Data("a file".utf8))
            device.server.vault(of: device.account) { $0.blobs[file.id] = sealed }
        }
    }

    private func file() throws -> AttachmentRef {
        let id = UUID().uuidString.lowercased()
        return AttachmentRef(id: id, filename: try ChangeVault.sealed("a file.txt"), mimeType: "text/plain", size: 6, data: id)
    }

    @Test func aFileThatAnotherDeviceTakesOutGoes() async throws {
        let device = try SealedDevice()
        let (id, file, chain) = (UUID().uuidString.lowercased(), try file(), [SyncKeys.newToken(), SyncKeys.newToken()])
        try plant(id, "with it", [file], [chain[1]], from: device)
        try await device.synced()
        #expect(try device.fileText(file) == "a file")
        try plant(id, "without it", [], chain, from: device)

        // Something else may still come that names it
        device.server.change { $0.after = { request, _ in
            request.path.hasSuffix("/pull") ? .failure(.networkConnectionLost) : nil
        } }
        try await device.syncing()
        #expect(try device.fileText(file) == "a file")
        device.server.change { $0.after = { _, _ in nil } }
        try await device.synced()
        #expect(try device.text(id) == "without it" && device.files.listBlobIds().isEmpty)
    }

    /// What names it is another note, an old version, or the other side of a conflict, or no server has it.
    @Test(arguments: ["a note", "a version", "a conflict", "no server"])
    func aFileThatIsStillWantedStays(by what: String) async throws {
        let device = try SealedDevice()
        let (id, file, chain) = (UUID().uuidString.lowercased(), try file(), [SyncKeys.newToken(), SyncKeys.newToken()])
        try plant(id, "with it", [file], [chain[1]], from: device)
        let another = UUID().uuidString.lowercased()
        switch what {
        case "a note": try plant(another, "another", [file], [SyncKeys.newToken()], from: device)
        case "a conflict": try plant(another, "another", [], [SyncKeys.newToken()], from: device)
        default: break
        }
        try await device.synced()
        switch what {
        case "a version":
            try device.write { try VersionRepository.createVersion(from: NoteRecord.fetchOne($0, key: id)!, reason: "sync", key: key, in: $0) }
        case "a conflict":
            try device.edit(another, "mine")
            try plant(another, "theirs", [file], [SyncKeys.newToken()], from: device)
        case "no server":
            try device.write { try $0.execute(sql: "UPDATE attachments SET uploaded = 0") }
            device.server.change { $0.before = { $0.method == "PUT" ? FakeSealedServer.refuse(413) : nil } }
        default: break
        }
        try plant(id, "without it", [], chain, from: device)
        try await device.synced()
        #expect(try device.text(id) == "without it" && device.fileText(file) == "a file")
        #expect(gets(of: file.id, device) == 1)
    }

    /// The other side had a file, and was deleted before anybody chose.
    @Test(arguments: [ConflictResolutionStrategy.keepLocal, .keepServer, nil])
    func theFilesOfTheOtherSideGoWithTheConflict(_ strategy: ConflictResolutionStrategy?) async throws {
        let device = try SealedDevice()
        let (id, file, chain) = (UUID().uuidString.lowercased(), try file(), (0..<3).map { _ in SyncKeys.newToken() })
        try plant(id, "first", [], [chain[2]], from: device)
        try await device.synced()
        try device.edit(id, "mine")
        try plant(id, "theirs", [file], Array(chain[1...]), from: device)
        try await device.synced()
        #expect(try device.conflict(id) != nil && device.fileText(file) == "a file")
        try device.plantDeletion(id, chain: chain)
        try await device.synced()
        if let strategy {
            _ = try await device.service.resolveConflict(noteId: id, strategy: strategy)
        } else {
            try device.notes.permanentlyDelete(id: id, key: key)
        }
        try await device.synced()
        #expect(try device.files.listBlobIds().isEmpty)
    }
}
