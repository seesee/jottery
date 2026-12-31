import CryptoKit
import Foundation
import GRDB
import os
import Testing

@testable import Jottery

/// What a device makes of the items that a server has.
struct SealedSyncPullTests {
    private let key = SealedDevice.key

    private func row(_ note: NoteRecord) throws -> Data {
        let encoder = JSONEncoder()
        encoder.outputFormatting = .sortedKeys
        return try encoder.encode(note)
    }

    private func uuid() -> String { UUID().uuidString.lowercased() }

    /// Two devices that have the same note.
    private func pair(_ text: String = "first") async throws -> (SealedDevice, SealedDevice, String) {
        let device = try SealedDevice()
        let id = try device.note(text)
        try await device.synced()
        let other = try device.another()
        try await other.synced()
        return (device, other, id)
    }

    // MARK: - The shared rules, carried out

    @Test(arguments: PullRulesFixture.cases.filter { $0.remote != .absent && $0.remote != .unverified })
    func eachRuleIsCarriedOut(_ item: PullRulesFixture.Case) throws {
        let device = try SealedDevice()
        let id = uuid()
        // The fixture's tokens are stand-ins
        var tokens: [String: String] = [:]
        func token(_ name: String) -> String {
            if let token = tokens[name] { return token }
            let token = SyncKeys.newToken()
            tokens[name] = token
            return token
        }

        switch item.local {
        case .none: break
        case .deleted(let own, let chain):
            let row = DeletionRecord(
                kind: "note", id: id, deletedAt: "2026-05-01T00:00:00.000Z", token: token(own),
                chain: try NoteRecord.encoded(chain.map(token)), sent: true, acceptedToken: token(own)
            )
            try device.write { try row.insert($0) }
        case .live(let own, let chain, let unsent, let onlyBinned, let deletedElsewhere):
            var note = try device.record(id, "mine", chain: [own.map(token) ?? "-"] + chain.dropFirst().map(token))
            if own == nil { (note.contentHash, note.parentHash, note.hashChain, note.syncHash) = (nil, nil, nil, nil) }
            if unsent { (note.needsSync, note.syncHash) = (true, nil) }
            (note.onlyBinned, note.deletedElsewhere) = (onlyBinned, deletedElsewhere)
            if onlyBinned || deletedElsewhere { (note.deleted, note.deletedAt) = (true, "2026-05-02T00:00:00.000Z") }
            try device.write { [note] in try note.insert($0) }
        }

        let remote: String
        switch item.remote {
        case .live(let own, let chain):
            remote = token(own)
            try device.plant(id, "theirs", chain: chain.map(token))
        case .gone(let own, let chain):
            remote = token(own)
            try device.plantDeletion(id, chain: chain.map(token))
        case .absent, .unverified: return
        }

        let body = try #require(try device.onServer("note", id))
        let before = (note: try device.stored(id), deletion: try device.deletion(id))
        var effects = SealedEffects()
        try device.write { db in
            var arrivals = SealedArrivals(
                items: device.items, joining: try #require(try SyncRepository.joining(in: db)),
                now: "2026-06-01T12:00:00.000Z", db: db
            )
            try arrivals.applyNote(id, body)
            effects = arrivals.effects
        }
        let (note, deletion) = (try device.stored(id), try device.deletion(id))

        switch item.action {
        case .report: Issue.record("only for what doesn't open")
        case .take where before.note?.contentHash == remote:
            // When joining it may differ; from then on it changes nothing
            #expect(note?.content == before.note?.content && effects.pulled == 0)
        case .ignore:
            #expect(try note.map(row) == before.note.map(row))
            #expect(deletion == before.deletion && !effects.hasMoreToPush && effects.changes.isEmpty)
        case .take:
            #expect(try device.text(id) == "theirs" && deletion == nil)
            #expect(note?.contentHash == remote && note?.syncHash == remote && note?.needsSync == false)
            #expect(note?.deletedElsewhere == false && effects.changes.updatedIds == [id])
        case .push:
            #expect(note?.content == before.note?.content && note?.needsSync == true && note?.syncHash == remote)
            #expect(effects.hasMoreToPush)
        case .conflict:
            #expect(note?.content == before.note?.content && note?.needsSync == true)
            #expect(try device.conflict(id)?.serverContentHash == remote && effects.conflictNoteIds == [id])
        case .delete:
            #expect(note?.content == before.note?.content && note?.deleted == true && note?.deletedElsewhere == true)
            #expect(note?.contentHash == remote && note?.needsSync == false)
            #expect(effects.changes.removedByServerIds == (before.note?.deleted == true ? [] : [id]))
        case .rebase:
            #expect(note?.content == before.note?.content && note?.needsSync == true && note?.syncHash == remote)
            #expect(note?.contentHash != before.note?.contentHash && note?.parentHash == remote)
            #expect(note?.deleted == before.note?.deleted && effects.hasMoreToPush)
        case .resendDeletion:
            #expect(note == nil && deletion?.sent == false && deletion?.acceptedToken == remote && effects.hasMoreToPush)
        }
    }

    // MARK: - Pages

    @Test func anotherDeviceGetsEverything() async throws {
        let device = try SealedDevice()
        let file = try device.file("a file")
        let id = try device.note("text", tags: ["One", "two"], files: [file])
        let extra = try ExtraFields.seal(["later": .string("field")], key: key)
        try device.write { try $0.execute(sql: "UPDATE notes SET extra = ?, color = 'red' WHERE id = ?", arguments: [extra, id]) }
        try device.notes.archive(id: id, key: key)
        let search = try device.search("mine")
        try await device.synced()

        let other = try device.another()
        let outcome = try await other.synced()
        #expect(outcome.pulled == 3 && outcome.pushed == 0 && outcome.changes.updatedIds == [id])
        let (mine, theirs) = (try #require(try device.stored(id)), try #require(try other.stored(id)))
        #expect(BodyComparison(key: key).difference(from: mine, to: theirs) == .none)
        #expect(mine.contentHash == theirs.contentHash && !theirs.needsSync && theirs.syncHash == theirs.contentHash)
        let ref = try #require(try JSONDecoder().decode([AttachmentRef].self, from: Data(theirs.attachments.utf8)).first)
        #expect(try other.fileText(ref) == "a file")
        #expect(try other.historyTexts(id) == ["text"] && other.history(id).allSatisfy(\.sent))
        #expect(try other.searchName(search) == "mine")
        // And has nothing to say about it
        #expect(try await other.pushed { try await other.synced() } == [])
        #expect(try await other.synced().pulled == 0)
    }

    /// The cursor is stored with its page, so a sync that ends goes on from there.
    @Test func aPullThatIsCutOffGoesOnFromItsLastPage() async throws {
        let device = try SealedDevice()
        for number in 0..<250 { try device.search("search \(number)") }
        try await device.synced()

        let other = try device.another()
        let pages = OSAllocatedCounter()
        other.server.change { $0.before = { request in
            guard request.name == "v2/sync/pull" else { return nil }
            return pages.next() == 2 ? .failure(.networkConnectionLost) : nil
        } }
        #expect(try await other.syncing().stop == .connectionLost)
        #expect(try other.searches.listAll(key: key).count == 200)
        let state = try #require(try other.sync.sealedState())
        #expect(state.cursor != nil && state.lastFullPull == nil)

        let outcome = try await other.synced()
        #expect(outcome.pulled == 50)
        #expect(try other.searches.listAll(key: key).count == 250 && other.sync.sealedState()?.lastFullPull != nil)
    }

    /// Every page is a good answer to its request, and there would be no end to them.
    @Test func aServerThatGoesRoundInCirclesIsLeft() async throws {
        struct Page: Encodable {
            let items: [WireItem], nextCursor: String, hasMore = true, remaining = 1, inboxCount = 0
        }
        let (device, _, id) = try await pair()
        let held = try #require(device.server.held("note", id, in: device.account))
        let pages = OSAllocatedCounter()
        device.server.change { $0.before = { request in
            guard request.name == "v2/sync/pull" else { return nil }
            let number = pages.next()
            // Not for ever, if it isn't left
            guard number < 20 else { return .failure(.networkConnectionLost) }
            return FakeSealedServer.json(Page(items: [held], nextCursor: number.isMultiple(of: 2) ? "one" : "two"))
        } }
        #expect(try await device.syncing().stop == .unreadableReply)
        #expect(pages.next() == 3)
        // The page that led back wasn't stored, and the next sync isn't caught in it either
        #expect(try device.sync.sealedState()?.cursor == "two")
        device.server.change { $0.before = { _ in nil } }
        try await device.synced()
    }

    @Test func aFullPullEveryThirtyDays() async throws {
        let (_, device, id) = try await pair()
        let before = try #require(try device.sync.sealedState())
        // Something that it missed, for whatever reason
        try device.write { try $0.execute(sql: "DELETE FROM notes WHERE id = ?", arguments: [id]) }
        device.clock.pass(days: 29)
        try await device.synced()
        #expect(try device.text(id) == nil && device.sync.sealedState()?.lastFullPull == before.lastFullPull)

        // Cut off, it still counts as one from the beginning
        device.clock.pass(days: 2)
        device.server.change { $0.after = { request, _ in request.name == "v2/sync/pull" ? .failure(.networkConnectionLost) : nil } }
        try await device.syncing()
        #expect(try device.sync.sealedState()?.isPullingAll == true && device.sync.sealedState()?.lastFullPull == before.lastFullPull)
        device.server.change { $0.after = { _, _ in nil } }
        try await device.synced()
        #expect(try device.text(id) == "first")
        #expect(try device.sync.sealedState()?.lastFullPull == device.clock.now.iso8601)
        #expect(try device.sync.sealedState()?.isPullingAll == false)

        // A clock put back to long before
        device.clock.pass(days: -400)
        try await device.synced()
        #expect(try device.sync.sealedState()?.lastFullPull == device.clock.now.iso8601)
    }

    @Test func syncAllPullsFromTheBeginning() async throws {
        let (_, device, id) = try await pair()
        try device.write { try $0.execute(sql: "DELETE FROM notes WHERE id = ?", arguments: [id]) }
        let pushed = try await device.pushed { try await device.service.forceFullSync() }
        #expect(try device.text(id) == "first" && pushed.isEmpty)
    }

    /// Version 1's cursor means nothing to version 2.
    @Test func theFirstPullStartsFromTheBeginning() async throws {
        let (device, _, id) = try await pair()
        let other = try SealedDevice(on: device.server, as: device.server.account(like: device.account), joined: false)
        try other.write { try $0.execute(sql: """
            INSERT INTO sync_metadata (id, pull_cursor, last_sync_at) VALUES (1, 'old', '2026-05-31T00:00:00.000Z')
            ON CONFLICT DO UPDATE SET pull_cursor = 'old'
            """) }
        try other.join()
        try await other.synced()
        #expect(try other.text(id) == "first" && other.sync.getMetadata()?.pullCursor == "old")
    }

    /// The list and the open note are refreshed once a page.
    @Test func eachPageIsToldOnce() async throws {
        let device = try SealedDevice()
        let ids = try (0..<150).map { try device.note("note \($0)") }
        try await device.synced()
        let other = try device.another()
        await other.service.setPostSyncHandler { [around = other.around] changes in
            around.state.withLock { $0.told.append(changes) }
        }
        try await other.synced()
        let told = other.around.state.withLock { $0.told }
        #expect(told.reduce(into: Set()) { $0.formUnion($1.updatedIds) } == Set(ids))
        #expect(told.dropLast().allSatisfy(\.isFromFailedSync) && told.last?.isFromFailedSync == false)
        #expect((3...5).contains(told.count))
    }

    // MARK: - Typed meanwhile

    /// Text that is in the editor when a page arrives counts as this device's side.
    @Test func whatIsTypedWhileAPageIsOnItsWayIsKept() async throws {
        let (device, other, id) = try await pair()
        try other.edit(id, "theirs")
        try await other.synced()
        device.around.state.withLock { $0.typing = { try? device.edit(id, "typed") } }
        try await device.synced()
        #expect(try device.text(id) == "typed" && device.conflict(id)?.serverContent == "theirs")
    }

    // MARK: - What doesn't open

    @Test func whatDoesNotOpenIsRecordedAndPassedOver() async throws {
        let (device, _, id) = try await pair()
        let held = try #require(device.server.held("note", id, in: device.account))
        var bad = held
        (bad.rev, bad.data) = (SyncKeys.newToken(), WireItem.bytes(200))
        device.server.plant(bad, in: device.account)
        device.server.plant(WireItem(kind: "whatsit"), in: device.account)
        let last = uuid()
        try device.plant(last, "after it", chain: [SyncKeys.newToken()])

        let outcome = try await device.synced()
        #expect(outcome.unverified.map(\.rev) == [bad.rev] && outcome.pulled == 1)
        #expect(try device.text(id) == "first" && device.text(last) == "after it")
        // Still so in the next sync, though it isn't pulled again
        #expect(try await device.synced().unverified.map(\.id) == [id])

        // Until it opens
        try device.plant(id, "good again", chain: [SyncKeys.newToken(), try #require(try device.stored(id)?.contentHash)])
        #expect(try await device.synced().unverified.isEmpty)
        #expect(try device.text(id) == "good again")
    }

    /// The genuine envelope of one note under the name of another, or with another revision.
    @Test func anItemThatIsNotWhatItSaysChangesNothing() async throws {
        let (device, _, id) = try await pair()
        let held = try #require(device.server.held("note", id, in: device.account))
        let (otherId, otherRev) = (uuid(), SyncKeys.newToken())
        var (moved, relabelled) = (held, held)
        moved.id = otherId
        relabelled.rev = otherRev
        for item in [moved, relabelled] { device.server.plant(item, in: device.account) }
        let outcome = try await device.synced()
        #expect(Set(outcome.unverified.map(\.id)) == [otherId, id])
        #expect(try device.text(otherId) == nil && device.text(id) == "first")
    }

    // MARK: - Conflicts

    @Test func aConflictHoldsTheServersSideWhole() async throws {
        let (device, other, id) = try await pair()
        let file = try other.file("theirs")
        try other.edit(id, "theirs")
        try other.notes.addAttachment(noteId: id, ref: file, key: key)
        let extra = try ExtraFields.seal(["later": .string("field")], key: key)
        try other.write { try $0.execute(sql: "UPDATE notes SET extra = ?, color = 'red' WHERE id = ?", arguments: [extra, id]) }
        try other.notes.togglePin(id: id, key: key)
        try await other.synced()
        try device.edit(id, "mine")
        let outcome = try await device.synced()
        #expect(outcome.conflictNoteIds == [id])

        let conflict = try #require(try device.conflict(id))
        let theirs = try #require(try other.stored(id))
        #expect(conflict.serverContent == "theirs" && conflict.localContent == "mine" && conflict.serverPinned)
        #expect(conflict.serverContentHash == theirs.contentHash && conflict.serverHashChain?.first == theirs.contentHash)
        #expect(conflict.serverExtra == ["later": .string("field")] && conflict.serverColor == "red")
        #expect(conflict.serverArchived == false && conflict.serverLocked == false && conflict.serverDeleted == false)
        #expect(conflict.serverKeyId == ChangeVault.syncKeys.keyId && conflict.serverGeneration == 1)
        #expect(conflict.serverCreatedAt == theirs.createdAt && conflict.serverModifiedAt == theirs.modifiedAt)
        #expect(conflict.serverDeletedForGoodAt == nil && conflict.ancestor?.content == "first")
        let ref = try #require(conflict.serverAttachments.first)
        #expect(ref.id == file.id && AttachmentFilename.isEncrypted(ref.filename))
        // The person may keep that side, so its file is here
        #expect(try device.fileText(ref) == "theirs")
        #expect(try device.read { try conflict.holdsServerSideWhole(in: $0) })

        // It is shown at once, and after a restart, and isn't pushed
        #expect(await device.service.pendingConflicts.map(\.id) == [id])
        #expect(try await device.pushed { try await device.synced() } == [])
        #expect(await device.reopened().service.pendingConflicts.map(\.serverContent) == ["theirs"])
    }

    @Test func aNewerCopyReplacesTheServersSide() async throws {
        let (device, other, id) = try await pair()
        try other.edit(id, "theirs")
        try await other.synced()
        try device.edit(id, "mine")
        try await device.synced()
        try other.edit(id, "theirs, later")
        try await other.synced()
        try await device.synced()
        #expect(try device.conflict(id)?.serverContent == "theirs, later" && device.text(id) == "mine")
        // It was built on the first, so that isn't lost, and comes by itself
        #expect(try device.historyTexts(id).filter { $0 == "theirs" }.count == 1)
        #expect(await device.service.pendingConflicts.map(\.serverContent) == ["theirs, later"])

        // One that wasn't takes the place of a text that is nowhere else
        try device.plant(id, "something else", chain: [SyncKeys.newToken()])
        try await device.synced()
        #expect(try device.conflict(id)?.serverContent == "something else")
        #expect(try device.historyTexts(id).contains("theirs, later"))
    }

    /// This device's push was taken, but it never heard, and met another copy meanwhile.
    @Test func aConflictEndsOnceTheServerHasThisSide() async throws {
        let (device, _, id) = try await pair()
        try device.edit(id, "mine")
        try device.plant(id, "theirs", chain: [SyncKeys.newToken()])
        try await device.synced()
        #expect(try device.conflict(id) != nil)
        let mine = try #require(try device.stored(id)?.contentHash)
        try device.plant(id, "mine", chain: [mine])
        try await device.synced()
        #expect(try device.conflict(id) == nil && device.stored(id)?.needsSync == false && device.text(id) == "mine")
        #expect(try device.historyTexts(id).contains("theirs"))
        #expect(await device.service.pendingConflicts.isEmpty)
    }

    /// The server has gone on from this device's side, and nobody there knew the other.
    @Test func aConflictEndsOnceTheServerHasBuiltOnThisSide() async throws {
        let (device, _, id) = try await pair()
        try device.edit(id, "mine")
        try device.plant(id, "theirs", chain: [SyncKeys.newToken()])
        try await device.synced()
        let mine = try #require(try device.stored(id)?.contentHash)
        try device.plant(id, "built on mine", chain: [SyncKeys.newToken(), mine])
        try await device.synced()
        #expect(try device.conflict(id) == nil && device.text(id) == "built on mine")
        #expect(try device.historyTexts(id).contains("theirs"))
        #expect(await device.service.pendingConflicts.isEmpty)
    }

    @Test func aConflictFromBeforeJoiningIsReplaced() async throws {
        let (device, other, id) = try await pair()
        let old = try ChangeVault.conflict(id: id, content: "from version 1")
        try ConflictRepository(db: other.db).save(old, key: key)
        try other.edit(id, "mine")
        try device.edit(id, "theirs")
        try await device.synced()
        try await other.synced()
        let conflict = try #require(try other.conflict(id))
        #expect(conflict.serverContent == "theirs" && conflict.serverGeneration == 1)
        #expect(try other.historyTexts(id).contains("from version 1"))
    }

    // MARK: - Deletions

    /// Through this client's own guard: the bin, with its history, and not sent back.
    @Test func aDeletionPutsTheNoteInTheBin() async throws {
        let (device, other, id) = try await pair()
        try other.notes.permanentlyDelete(id: id, key: key)
        try await other.synced()
        let outcome = try await device.synced()
        #expect(outcome.changes.removedByServerIds == [id])
        #expect(try device.text(id) == "bin: first" && device.historyTexts(id) == ["first"])
        #expect(try device.stored(id)?.deletedElsewhere == true && device.stored(id)?.needsSync == false)
        #expect(try await device.pushed { try await device.synced() } == [])

        try device.notes.restore(id: id, key: key)
        try await device.synced()
        try await other.synced()
        #expect(try other.text(id) == "first" && other.historyTexts(id) == ["first"] && other.deletion(id) == nil)
    }

    @Test func anUnsentEditOutlivesADeletion() async throws {
        let (device, other, id) = try await pair()
        try other.notes.permanentlyDelete(id: id, key: key)
        try await other.synced()
        try device.edit(id, "mine")
        try await device.synced()
        #expect(try device.textOnServer(id) == "mine" && device.stored(id)?.needsSync == false && !device.stored(id)!.deleted)
        try await other.synced()
        #expect(try other.text(id) == "mine")
    }

    /// The person was asked, and still is, now about a deletion.
    @Test func aDeletionTakesTheServersSideInAConflict() async throws {
        let (device, other, id) = try await pair()
        try other.edit(id, "theirs")
        try await other.synced()
        try device.edit(id, "mine")
        try await device.synced()
        try other.notes.permanentlyDelete(id: id, key: key)
        try await other.synced()
        let deletion = try #require(try other.deletion(id))
        for _ in 0..<2 {
            try await device.synced()
            let conflict = try #require(try device.conflict(id))
            #expect(conflict.serverDeletedForGoodAt == deletion.deletedAt && conflict.serverContentHash == deletion.token)
            #expect(conflict.serverHashChain?.first == deletion.token && conflict.serverContent == "theirs")
            #expect(try device.text(id) == "mine")
        }
    }

    // MARK: - Versions

    @Test func aVersionUnderAnIdThatIsTakenHereLeavesBoth() async throws {
        let (device, _, id) = try await pair()
        var mine = NoteVersionRecord.from(try #require(try device.stored(id)), reason: "sync")
        (mine.versionKey, mine.content, mine.contentHash) = ("\(id):9", try ChangeVault.sealed("mine"), SyncKeys.newToken())
        try device.write { [mine] in try mine.insert($0) }
        try device.plant(version: "theirs", key: "\(id):9", of: id)
        // Pulled before it was ever pushed
        device.server.change { $0.before = { request in
            request.pushed.contains(where: \.isVersion) ? FakeSealedServer.refuse(413) : nil
        } }
        try await device.synced()
        #expect(try Set(device.historyTexts(id)) == ["first", "mine", "theirs"])
        let own = try #require(try device.history(id).first { try ChangeVault.opened($0.content) == "mine" })
        #expect(own.versionKey != "\(id):9" && !own.sent)
        device.server.change { $0.before = { _ in nil } }
        device.clock.pass(days: 2)
        try await device.synced()
        #expect(try device.history(id).allSatisfy(\.sent))
    }

    // MARK: - Searches

    /// Nobody is asked: the later one wins, and the server's if neither is later.
    @Test(arguments: [("2026-05-01T00:00:00.000Z", "2026-05-02T00:00:00Z", "mine"),
                      ("2026-05-02T00:00:00Z", "2026-05-01T00:00:00.000Z", "theirs"),
                      ("2026-05-02T00:00:00.000Z", "2026-05-02T00:00:00Z", "theirs")])
    func aSearchThatBothChanged(theirs: String, mine: String, winner: String) async throws {
        let device = try SealedDevice()
        let id = try device.search("first")
        try await device.synced()
        let other = try device.another()
        try await other.synced()
        for (each, name, date) in [(other, "theirs", theirs), (device, "mine", mine)] {
            try each.write { db in
                try each.searches.recordChange(id: id, key: key, at: date, in: db) { $0.name = try ChangeVault.sealed(name) }
            }
        }
        try await other.synced()
        try await device.synced()
        try await other.synced()
        for each in [device, other] {
            #expect(try each.searchName(id) == winner && each.storedSearch(id)?.needsSync == false)
        }
        #expect(try device.storedSearch(id)?.contentHash == other.storedSearch(id)?.contentHash)
    }

    @Test func aSearchThatIsDeletedElsewhere() async throws {
        for isEdited in [false, true] {
            let device = try SealedDevice()
            let id = try device.search("first")
            try await device.synced()
            let token = try #require(try device.storedSearch(id)?.contentHash)
            try device.plantDeletion(id, kind: "search", chain: [SyncKeys.newToken(), token])
            if isEdited {
                try device.write { db in
                    try device.searches.recordChange(id: id, key: key, in: db) { $0.name = try ChangeVault.sealed("mine") }
                }
            }
            try await device.synced()
            #expect(try device.searchName(id) == (isEdited ? "mine" : nil))
            #expect(try (device.deletion(id, kind: "search")?.sent == true) == !isEdited)
            #expect(try await device.pushed { try await device.synced() } == [])
        }
    }

    // MARK: - The same id deleted here

    @Test func aNoteDeletedHereThatTheServerStillHas() async throws {
        let (device, _, id) = try await pair()
        let accepted = try #require(try device.stored(id)?.contentHash)
        try device.notes.permanentlyDelete(id: id, key: key)
        try await device.synced()
        // The server was put back to before the deletion
        try device.plant(id, "first", chain: [accepted])
        try await device.synced()
        #expect(try device.textOnServer(id) == "deleted" && device.text(id) == nil)
        #expect(try device.deletion(id)?.sent == true)
    }
}

/// Counts from 0.
final class OSAllocatedCounter: Sendable {
    private let count = OSAllocatedUnfairLock(initialState: 0)
    func next() -> Int { count.withLock { defer { $0 += 1 }; return $0 } }
}
