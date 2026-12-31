import CryptoKit
import Foundation
import GRDB
import Testing

@testable import Jottery

/// What a device sends to a sealed account, and what it makes of the answers.
struct SealedSyncPushTests {
    private let key = SealedDevice.key

    /// A device and a note that the server has as it is.
    private func settled(_ text: String = "first") async throws -> (SealedDevice, String) {
        let device = try SealedDevice()
        let id = try device.note(text)
        try await device.synced()
        return (device, id)
    }

    // MARK: - What goes, and in which order

    @Test func everythingNewGoesUpAndIsThenKnownToBeThere() async throws {
        let device = try SealedDevice()
        let (gone, goneSearch) = (try device.note("gone"), try device.search("gone"))
        let file = try device.file("a file")
        let note = try device.note("with a file", tags: ["One", "two"], files: [file])
        let search = try device.search("mine")
        try device.notes.permanentlyDelete(id: gone, key: key)
        try device.write { db in
            try db.execute(sql: "DELETE FROM saved_searches WHERE id = ?", arguments: [goneSearch])
            try DeletionRecord(kind: "search", id: goneSearch, deletedAt: "2026-05-01T00:00:00.000Z", token: SyncKeys.newToken()).insert(db)
        }

        let requests = try await device.requests { try await device.synced() }
        #expect(requests.prefix(4) == ["v2/vault", "v2/sync/push", "v2/blobs", "v2/sync/push"])
        let pushes = device.server.requests.filter { $0.name == "v2/sync/push" }.map(\.pushed)
        try #require(pushes.count == 2)
        #expect(Set(pushes[0].map(\.name)) == ["note \(gone)", "search \(goneSearch)"] && pushes[0].allSatisfy(\.gone))
        #expect(pushes[1].map(\.kind) == ["note", "version", "search"])
        #expect(pushes[1].map(\.id).first == note && pushes[1].map(\.id).last == search)

        guard case .note(let body) = try device.onServer("note", note) else { return #expect(Bool(false)) }
        #expect(body.content == "with a file" && body.tags == ["One", "two"] && body.attachments.map(\.id) == [file.id])
        #expect(body.attachments.first?.filename == "a file.txt")
        let blob = try #require(device.server.vault(of: device.account).blobs[file.id])
        #expect(try device.items.keys.openBlob(id: file.id, blob) == Data("a file".utf8))

        let stored = try #require(try device.stored(note))
        #expect(!stored.needsSync && stored.syncHash == stored.contentHash && stored.syncedAt != nil)
        #expect(try device.storedSearch(search)?.needsSync == false)
        #expect(try device.deletion(gone)?.sent == true && device.deletion(goneSearch, kind: "search")?.sent == true)
        #expect(try device.history(note).map(\.sent) == [true])

        #expect(try await device.pushed { try await device.synced() } == [])
    }

    /// Every state that is sent is in the note's history, as it always was, but one that differs
    /// only in a flag isn't there twice.
    @Test func aStateThatIsSentGoesIntoHistoryOnce() async throws {
        let (device, id) = try await settled()
        try device.notes.togglePin(id: id, key: key)
        try await device.synced()
        #expect(try device.historyTexts(id) == ["first"])
        try device.edit(id, "second")
        try await device.synced()
        #expect(try device.historyTexts(id) == ["first", "second"])
        try device.notes.softDelete(id: id, key: key)
        try await device.synced()
        #expect(try device.historyTexts(id) == ["first", "second"])
        #expect(try device.textOnServer(id) == "bin: second")
    }

    /// From before there were hashes. Every device makes the same token for one.
    @Test func whatHasNoHashGoesUnderItsLegacyToken() async throws {
        let device = try SealedDevice(joined: false)
        let (id, search) = (try device.note("old"), try device.search("old"))
        try device.write { db in
            try db.execute(sql: "UPDATE notes SET content_hash = NULL, parent_hash = NULL, hash_chain = NULL, sync_hash = NULL")
            // Versions from then have numbers
            try NoteVersionRecord.from(NoteRecord.fetchOne(db, key: id)!, reason: "sync").insert(db)
        }
        try device.join()
        let record = try #require(try device.stored(id))
        let token = try record.ownToken(keys: device.items.keys)
        try await device.synced()

        #expect(try device.stored(id)?.contentHash == token && device.stored(id)?.needsSync == false)
        #expect(device.server.held("note", id, in: device.account)?.rev == (try device.items.keys.revisionId(.note, id: id, token: token)))
        #expect(try device.storedSearch(search)?.needsSync == false && device.storedSearch(search)?.contentHash?.isEmpty == false)
        #expect(try device.history(id).allSatisfy(\.sent))
        #expect(try await device.pushed { try await device.synced() } == [])
    }

    // MARK: - Changed while it is on its way

    struct Meanwhile: Sendable, CustomTestStringConvertible {
        let testDescription: String
        var onlyBinned = false
        let change: @Sendable (SealedDevice, String) throws -> Void

        static let all = [
            Meanwhile(testDescription: "typed in") { try $0.edit($1, "typed meanwhile") },
            Meanwhile(testDescription: "pinned") { try $0.notes.togglePin(id: $1, key: SealedDevice.key) },
            Meanwhile(testDescription: "put in the bin", onlyBinned: true) { try $0.notes.softDelete(id: $1, key: SealedDevice.key) },
            Meanwhile(testDescription: "typed in, then put in the bin") {
                try $0.edit($1, "typed meanwhile")
                try $0.notes.softDelete(id: $1, key: SealedDevice.key)
            },
        ]
    }

    /// Have `change` happen when the server has the push that brings a note, but not yet the device.
    private func onceTaken(_ id: String, by device: SealedDevice, _ change: @escaping @Sendable () throws -> Void) {
        device.server.change { $0.after = { [server = device.server] request, _ in
            guard request.pushed.contains(where: { $0.name == "note \(id)" }) else { return nil }
            server.change { $0.after = { _, _ in nil } }
            try? change()
            return nil
        } }
    }

    @Test(arguments: Meanwhile.all) func aChangeMadeMeanwhileStaysUnsent(_ meanwhile: Meanwhile) async throws {
        let (device, id) = try await settled()
        try device.edit(id, "second")
        let pushed = try #require(try device.stored(id)?.contentHash)
        onceTaken(id, by: device) {
            try meanwhile.change(device, id)
            // The answer to the pull says nothing, so that what the push did is there to see
            device.server.change { $0.before = { $0.name == "v2/sync/pull" ? .failure(.networkConnectionLost) : nil } }
        }
        #expect(try await device.syncing().stop == .connectionLost)

        let stored = try #require(try device.stored(id))
        #expect(stored.needsSync && stored.contentHash != pushed && stored.syncHash == pushed)
        #expect(stored.onlyBinned == meanwhile.onlyBinned)

        device.server.change { $0.before = { _ in nil } }
        try await device.synced()
        #expect(try device.stored(id)?.needsSync == false && device.textOnServer(id) == device.text(id))
        #expect(try device.conflict(id) == nil)
    }

    /// Then its chain has no room for the token that the push took up, and still both sides have the same.
    @Test func moreSavesThanAChainHoldsWhileAPushIsOnItsWay() async throws {
        let (device, id) = try await settled()
        let searchId = try device.search("first")
        try await device.synced()
        try device.edit(id, "second")
        try device.write { db in
            try device.searches.recordChange(id: searchId, key: SealedDevice.key, in: db) { $0.name = try ChangeVault.sealed("second") }
        }
        device.server.change { $0.after = { request, _ in
            guard !request.pushed.isEmpty else { return nil }
            device.server.change { $0.after = { _, _ in nil } }
            for save in 0..<60 {
                try? device.edit(id, "third \(save)")
                try? device.write { db in
                    try device.searches.recordChange(id: searchId, key: SealedDevice.key, in: db) { $0.name = try ChangeVault.sealed("third \(save)") }
                }
            }
            return nil
        } }
        for _ in 0..<2 { try await device.synced() }
        guard case .note(let note)? = try device.onServer("note", id),
              case .search(let search)? = try device.onServer("search", searchId) else { return #expect(Bool(false)) }
        #expect(note.content == "third 59" && note.hashChain.count == Chain.maxLength)
        #expect(try device.stored(id)?.hashChain == NoteRecord.encoded(note.hashChain))
        #expect(search.name == "third 59")
        #expect(try device.storedSearch(searchId)?.hashChain == NoteRecord.encoded(search.hashChain))
    }

    @Test func aNoteDeletedMeanwhileIsDeletedThereTheNextTime() async throws {
        let (device, id) = try await settled()
        try device.edit(id, "second")
        let pushed = try #require(try device.stored(id)?.contentHash)
        onceTaken(id, by: device) {
            try device.notes.permanentlyDelete(id: id, key: SealedDevice.key)
            device.server.change { $0.before = { $0.name == "v2/sync/pull" ? .failure(.networkConnectionLost) : nil } }
        }
        try await device.syncing()
        #expect(try device.deletion(id)?.sent == false && device.deletion(id)?.acceptedToken == pushed)
        device.server.change { $0.before = { _ in nil } }
        try await device.synced()
        #expect(try device.textOnServer(id) == "deleted" && device.stored(id) == nil)
    }

    /// The same for a search.
    @Test(arguments: [false, true]) func aSearchChangedMeanwhileStaysUnsent(isDeleted: Bool) async throws {
        let device = try SealedDevice()
        let id = try device.search("first")
        try await device.synced()
        @Sendable func rename(_ name: String) throws {
            try device.write { db in
                try device.searches.recordChange(id: id, key: SealedDevice.key, in: db) { $0.name = try ChangeVault.sealed(name) }
            }
        }
        try rename("second")
        let pushed = try #require(try device.storedSearch(id)?.contentHash)
        device.server.change { $0.after = { request, _ in
            guard request.pushed.contains(where: { $0.name == "search \(id)" }) else { return nil }
            device.server.change { $0.after = { _, _ in nil } }
            if isDeleted { _ = try? device.searches.delete(id: id, key: SealedDevice.key) } else { try? rename("third") }
            device.server.change { $0.before = { $0.name == "v2/sync/pull" ? .failure(.networkConnectionLost) : nil } }
            return nil
        } }
        #expect(try await device.syncing().stop == .connectionLost)
        #expect(try device.storedSearch(id).map { $0.needsSync && $0.syncHash == pushed && $0.contentHash != pushed } == true)

        device.server.change { $0.before = { _ in nil } }
        try await device.synced()
        let other = try device.another()
        try await other.synced()
        #expect(try other.searchName(id) == (isDeleted ? "second" : "third") && other.storedSearch(id)?.deleted == isDeleted)
        #expect(try await device.pushed { try await device.synced() } == [])
    }

    /// The mark that another device deleted the note goes only with the change that restored it.
    @Test func restoredFromAnotherDevicesDeletion() async throws {
        for isChangedMeanwhile in [false, true] {
            let (device, id) = try await settled()
            let other = try device.another()
            try await other.synced()
            try other.notes.permanentlyDelete(id: id, key: key)
            try await other.synced()
            try await device.synced()
            #expect(try device.stored(id)?.deletedElsewhere == true)

            try device.notes.restore(id: id, key: key)
            onceTaken(id, by: device) {
                if isChangedMeanwhile { try device.edit(id, "typed meanwhile") }
                device.server.change { $0.before = { $0.name == "v2/sync/pull" ? .failure(.networkConnectionLost) : nil } }
            }
            try await device.syncing()
            #expect(try device.stored(id)?.deletedElsewhere == isChangedMeanwhile)
            device.server.change { $0.before = { _ in nil } }
            try await device.synced()
            #expect(try device.stored(id)?.deletedElsewhere == false)
            // With its history, which went with the deletion
            #expect(try device.history(id).allSatisfy(\.sent) && !device.history(id).isEmpty)
            #expect(try device.history(id).allSatisfy { device.server.held("version", $0.versionKey, in: device.account) != nil })
        }
    }

    // MARK: - An answer that doesn't come

    /// Nothing is known then, so nothing is marked, and the same tokens go again.
    @Test(arguments: ["v2/blobs", "v2/sync/push"], [
        FakeSealedServer.Reply.failure(.networkConnectionLost), .failure(.timedOut), .status(502),
    ])
    func aLostAnswerDoesNoHarm(to request: String, _ reply: FakeSealedServer.Reply) async throws {
        let device = try SealedDevice()
        let gone = try device.note("gone")
        let note = try device.note("mine", files: [try device.file("a file")])
        try device.search("mine")
        try await device.synced()
        try device.edit(note, "changed")
        try device.notes.permanentlyDelete(id: gone, key: key)
        let (fresh, search) = (try device.note("new", files: [try device.file("another")]), try device.search("new"))

        device.server.change { $0.after = { asked, _ in asked.name == request && asked.method != "GET" ? reply : nil } }
        // Deletions go in a push of their own, so it takes two to lose all of them
        for _ in 0..<2 { #expect(try await device.syncing().stop != nil) }
        // Files stop nothing else
        let isUnsent = request == "v2/sync/push"
        #expect(try device.stored(note)?.needsSync == isUnsent && device.stored(fresh)?.needsSync == isUnsent)
        #expect(try device.deletion(gone)?.sent == !isUnsent && device.storedSearch(search)?.needsSync == isUnsent)
        #expect(try device.sync.heldBackItems().isEmpty)

        let tokens = try [note, fresh].map { try device.stored($0)?.contentHash }
        device.server.change { $0.after = { _, _ in nil } }
        try await device.synced()
        #expect(try [note, fresh].map { try device.stored($0)?.contentHash } == tokens)
        #expect(try device.textOnServer(note) == "changed" && device.textOnServer(gone) == "deleted" && device.textOnServer(fresh) == "new")
        #expect(try device.read { try Int.fetchOne($0, sql: "SELECT COUNT(*) FROM note_sync_metadata") } == 0)
        #expect(try await device.pushed { try await device.synced() } == [])
    }

    // MARK: - A rejection that says too little, or too much

    /// Its answer had no room for the server's copy, which it has for the item by itself.
    @Test func aRejectionWithoutACopyIsAskedForByItself() async throws {
        let (device, id) = try await settled()
        let other = try device.another()
        try await other.synced()
        try other.edit(id, "theirs")
        try await other.synced()
        try device.edit(id, "mine")
        try device.note("another")

        let server = device.server
        server.change { $0.after = { request, reply in request.pushed.count > 1 ? withoutHeads(reply) : nil } }
        try await device.synced()
        #expect(try device.conflict(id)?.serverContent == "theirs")

        // And if it still says nothing, that's told, and the item isn't sent over and over
        try device.write { try ConflictRepository.remove(noteId: id, in: $0) }
        server.change { $0.after = { request, reply in request.pushed.isEmpty ? nil : withoutHeads(reply) } }
        server.vault(of: device.account) { vault in
            vault.items = vault.items.mapValues { held in held }
        }
        let pushed = try await device.pushed {
            let outcome = try await device.synced()
            #expect(outcome.unverified.map(\.id) == [id] && outcome.unverified.first?.reason == "noHead")
        }
        #expect(pushed.filter { $0 == "note \(id)" }.count == 2)
        #expect(try device.stored(id)?.needsSync == true && device.text(id) == "mine")

        // A pull of everything brings the server's copies again, but says nothing of a push
        device.clock.pass(days: 31)
        #expect(try await device.synced().unverified.map(\.reason) == ["noHead"])
        try device.write { db in
            for reason in ["contradiction", "unreadable", "sealed", "wrongItem", "wrongRevision"] {
                try SyncRepository.recordUnverified(kind: "note", id: reason, rev: "", reason: reason, in: db)
            }
            try SyncRepository.beginFullPull(in: db)
        }
        #expect(try device.sync.unverifiedItems().map(\.reason) == ["noHead", "contradiction"])
    }

    /// The server was told that the push is built on that very copy.
    @Test func aRejectionThatContradictsItselfChangesNothing() async throws {
        let (device, id) = try await settled()
        let head = try #require(device.server.held("note", id, in: device.account))
        try device.edit(id, "mine")
        device.server.change { $0.after = { request, reply in
            request.pushed.contains { $0.id == id && $0.kind == "note" } ? rejecting(request.pushed, head) : nil
        } }
        let outcome = try await device.synced()
        #expect(outcome.unverified.map(\.id) == [id] && outcome.unverified.first?.reason == "contradiction")
        #expect(try device.text(id) == "mine" && device.stored(id)?.needsSync == true && device.conflict(id) == nil)

        // Once it takes it, that's over
        device.server.change { $0.after = { _, _ in nil } }
        #expect(try await device.synced().unverified.isEmpty)
        #expect(try device.textOnServer(id) == "mine")
    }

    @Test func aRejectionWithACopyThatDoesNotOpen() async throws {
        let (device, id) = try await settled()
        var head = WireItem(id: id)
        head.data = WireItem.bytes(100)
        device.server.plant(head, in: device.account)
        try device.edit(id, "mine")
        let outcome = try await device.synced()
        #expect(outcome.unverified.map(\.rev) == [head.rev])
        #expect(try device.text(id) == "mine" && device.stored(id)?.needsSync == true)
    }

    // MARK: - Deletions that aren't taken

    @Test func aDeletionThatLosesBringsTheNoteBack() async throws {
        let (device, id) = try await settled()
        let other = try device.another()
        try await other.synced()
        try other.edit(id, "theirs")
        try await other.synced()
        try device.notes.permanentlyDelete(id: id, key: key)
        try await device.synced()
        #expect(try device.text(id) == "theirs" && device.deletion(id) == nil)
        #expect(try device.textOnServer(id) == "theirs")
    }

    @Test func aDeletionThatMeetsAnotherIsDone() async throws {
        let (device, id) = try await settled()
        let other = try device.another()
        try await other.synced()
        for each in [device, other] { try each.notes.permanentlyDelete(id: id, key: key) }
        try await other.synced()
        try await device.synced()
        #expect(try device.deletion(id)?.sent == true)
        #expect(try device.deletion(id)?.token == other.deletion(id)?.token)
        #expect(try await device.pushed { try await device.synced() } == [])
    }

    /// No server can have the note, and no client would read its deletion.
    @Test func aDeletionWhoseIdIsNoUuidIsSettledHere() async throws {
        let device = try SealedDevice()
        try device.write { try DeletionRecord(kind: "note", id: "an old id", deletedAt: "2026-01-01T00:00:00Z").insert($0) }
        #expect(try await device.pushed { try await device.synced() } == [])
        #expect(try device.deletion("an old id")?.sent == true)
        #expect(try device.sync.heldBackItems().isEmpty)
    }

    @Test func aNoteImportedAgainWhileItsDeletionGoesUp() async throws {
        let (device, id) = try await settled()
        let original = try #require(try device.stored(id))
        try device.notes.permanentlyDelete(id: id, key: key)
        onceTaken(id, by: device) { try device.notes.recordImport(original, key: SealedDevice.key) }
        for _ in 0..<2 { try await device.synced() }
        #expect(try device.text(id) == "first" && device.stored(id)?.needsSync == false && device.conflict(id) == nil)
        #expect(try device.textOnServer(id) == "first")
    }

    // MARK: - A full account

    /// Deletions make room, so they go first and by themselves.
    @Test func aFullAccountTakesDeletionsAndIsStillPulled() async throws {
        let (device, id) = try await settled()
        let kept = try device.note("to be deleted")
        try await device.synced()
        let other = try device.another()
        try other.note("theirs")
        try await other.synced()

        try device.edit(id, "mine")
        try device.note("new", files: [try device.file("large")])
        try device.notes.permanentlyDelete(id: kept, key: key)
        device.server.change { $0.isFull = true }
        var outcome: SealedSyncOutcome?
        let requests = try await device.requests { outcome = try await device.syncing() }

        #expect(outcome?.stop == .overQuota && outcome?.pulled ?? 0 > 0)
        #expect(try device.textOnServer(kept) == "deleted")
        #expect(try device.stored(id)?.needsSync == true && device.sync.heldBackItems().map(\.kind) == ["file"])
        // The deletions, the file, the notes, and no more
        #expect(requests.filter { $0 != "v2/vault" && $0 != "v2/sync/pull" } == ["v2/sync/push", "v2/blobs", "v2/sync/push"])

        device.server.change { $0.isFull = false }
        try await device.synced()
        #expect(try device.textOnServer(id) == "mine")
    }

    // MARK: - Held back

    @Test func anItemThatIsRefusedDoesNotStopTheOthers() async throws {
        let device = try SealedDevice()
        let (bad, good) = (try device.note("bad"), try device.note("good"))
        device.server.change { $0.isBad = { $0.id == bad } }
        let outcome = try await device.synced()
        #expect(outcome.heldBack.map(\.id) == [bad] && outcome.heldBack.first?.reason == "badRequest")
        #expect(try device.textOnServer(good) == "good" && device.stored(bad)?.needsSync == true)

        // Not again until it changes, or a day has passed
        #expect(try await device.pushed { try await device.synced() }.filter { $0 == "note \(bad)" } == [])
        device.clock.pass(days: 0.9)
        #expect(try await device.pushed { try await device.synced() }.filter { $0 == "note \(bad)" } == [])
        try device.edit(bad, "changed")
        #expect(try await device.pushed { try await device.synced() }.contains("note \(bad)"))
        device.clock.pass(days: 1.1)
        device.server.change { $0.isBad = { _ in false } }
        #expect(try await device.synced().heldBack.isEmpty)
        #expect(try device.textOnServer(bad) == "changed")
    }

    /// A clock that was put back mustn't hold it for as long as it was wrong.
    @Test func aClockPutBackDoesNotHoldItLonger() async throws {
        let device = try SealedDevice()
        let id = try device.note("bad")
        try device.note("good")
        device.server.change { $0.isBad = { $0.id == id } }
        try await device.synced()
        device.clock.pass(days: -400)
        device.server.change { $0.isBad = { _ in false } }
        try await device.synced()
        #expect(try device.textOnServer(id) == "bad")
    }

    @Test func anItemTooLargeByItselfIsHeldBack() async throws {
        let device = try SealedDevice()
        let large = try device.note(String(repeating: "x", count: 12 * 1024 * 1024))
        let good = try device.note("good")
        let outcome = try await device.synced()
        #expect(outcome.heldBack.contains { $0.id == large && $0.reason == "tooLarge" })
        #expect(try device.textOnServer(good) == "good")
        #expect(await device.service.tooLarge == TooLargeToSync(notes: 1))
    }

    /// A server that calls everything bad says nothing about any of it.
    @Test func aServerThatRefusesEverythingIsNotUnderstood() async throws {
        let device = try SealedDevice()
        for name in ["one", "two", "three"] { try device.note(name) }
        device.server.change { $0.isBad = { _ in true } }
        let outcome = try await device.syncing()
        #expect(outcome.stop == .unreadableReply && outcome.heldBack.isEmpty)

        device.server.change { $0.isBad = { _ in false } }
        #expect(try await device.synced().pushed > 0)
    }

    /// One that can't be read here is told by its field, and what is in it isn't.
    @Test func anItemThatCannotBeWrittenIsHeldBack() async throws {
        let device = try SealedDevice()
        let (bad, good) = (try device.note("bad"), try device.note("good"))
        try device.write { try $0.execute(sql: "UPDATE notes SET tags = 'not encrypted' WHERE id = ?", arguments: [bad]) }
        let outcome = try await device.synced()
        #expect(outcome.heldBack.map(\.id) == [bad] && outcome.heldBack.first?.reason == "tags")
        #expect(try device.textOnServer(good) == "good" && device.textOnServer(bad) == nil)
        // It isn't there any more, and neither is what was said of it
        try device.write { try $0.execute(sql: "DELETE FROM notes WHERE id = ?", arguments: [bad]) }
        #expect(try await device.synced().heldBack.isEmpty)
    }

    // MARK: - Versions

    @Test func versionsGoByTheirOwnMark() async throws {
        let (device, id) = try await settled()
        let note = try #require(try device.stored(id))
        func version(_ versionKey: String, _ text: String, of noteId: String) throws -> NoteVersionRecord {
            var version = NoteVersionRecord.from(note, reason: "sync")
            (version.versionKey, version.noteId) = (versionKey, noteId)
            (version.content, version.contentHash) = (try ChangeVault.sealed(text), SyncKeys.newToken())
            return version
        }
        let (mine, numbered, orphan) = (UUID().uuidString.lowercased(), "\(id):7", UUID().uuidString.lowercased())
        try device.write { db in
            for version in try [
                version(mine, "older", of: id), version(numbered, "from before", of: id),
                version(NoteVersionRecord.deviceLocalKey(noteId: id), "only here", of: id),
                version(orphan, "whose note is gone", of: UUID().uuidString.lowercased()),
            ] { try version.insert(db) }
        }
        #expect(try device.stored(id)?.needsSync == false)
        #expect(try await Set(device.pushed { try await device.synced() }) == ["version \(mine)", "version \(numbered)"])
        #expect(try await device.pushed { try await device.synced() } == [])
    }

    /// Two devices can come to one id in the way that ids were made before.
    @Test func aVersionWhoseIdIsTakenGetsAnotherOne() async throws {
        let (device, id) = try await settled()
        let other = try device.another()
        try await other.synced()
        for (each, text) in [(device, "mine"), (other, "theirs")] {
            var version = NoteVersionRecord.from(try #require(try each.stored(id)), reason: "sync")
            (version.versionKey, version.content, version.contentHash) = ("\(id):9", try ChangeVault.sealed(text), SyncKeys.newToken())
            try each.write { [version] in try version.insert($0) }
        }
        try await other.synced()
        // By the answer alone, before the other one is pulled
        device.server.change { $0.before = { $0.name == "v2/sync/pull" ? .status(500) : nil } }
        try await device.syncing()
        #expect(try device.history(id).contains { !$0.sent && $0.versionKey != "\(id):9" })
        device.server.change { $0.before = { _ in nil } }
        try await device.synced()
        #expect(try Set(device.historyTexts(id)) == ["first", "mine", "theirs"])
        #expect(try device.history(id).first { $0.versionKey == "\(id):9" }.map { try ChangeVault.opened($0.content) } == "theirs")
        #expect(try device.history(id).allSatisfy(\.sent))
        try await other.synced()
        #expect(try Set(other.historyTexts(id)) == ["first", "mine", "theirs"])
    }

    // MARK: - More than one request

    @Test func aGreatManyItemsGoInRequestsThatTheServerTakes() async throws {
        let device = try SealedDevice()
        let texts = (0..<12).map { "\($0) " + String(repeating: "x", count: 700_000) }
        let ids = try texts.map { try device.note($0) }
        try await device.synced()
        #expect(try ids.map { try device.textOnServer($0) } == texts)
        #expect(device.server.requests.filter { $0.name == "v2/sync/push" }.count > 3)
        #expect(try device.read { try Int.fetchOne($0, sql: "SELECT COUNT(*) FROM notes WHERE needs_sync = 1") } == 0)
    }
}

// MARK: - Answers no server should give

private struct Answer: Codable {
    struct Name: Codable { let kind, id: String, rev: String? }
    struct Rejection: Codable { let kind, id: String, head, ancestor: WireItem? }
    var accepted: [Name], rejected: [Rejection], skipped: [Name], missingBlobs: [String]
}

private func withoutHeads(_ reply: FakeSealedServer.Reply) -> FakeSealedServer.Reply? {
    guard case .parts(200, let parts, _) = reply, var answer = try? JSONDecoder().decode(Answer.self, from: parts[0]) else { return nil }
    answer.rejected = answer.rejected.map { Answer.Rejection(kind: $0.kind, id: $0.id, head: nil, ancestor: nil) }
    return FakeSealedServer.json(answer)
}

/// Rejects the item that `head` is of, and takes the rest.
private func rejecting(_ items: [WireItem], _ head: WireItem) -> FakeSealedServer.Reply {
    FakeSealedServer.json(Answer(
        accepted: items.filter { $0.name != head.name }.map { Answer.Name(kind: $0.kind, id: $0.id, rev: $0.rev) },
        rejected: [Answer.Rejection(kind: head.kind, id: head.id, head: head, ancestor: nil)], skipped: [], missingBlobs: []
    ))
}
