import CryptoKit
import Foundation
import GRDB
import Testing

@testable import Jottery

/// How a conflict of a sealed account is settled: as it was shown, and as what it is.
struct SealedSyncConflictTests {
    private let key = SealedDevice.key
    typealias Strategy = ConflictResolutionStrategy

    /// A device that has "mine", and a conflict with "theirs" of another.
    private func inConflict(files: Bool = false) async throws -> (device: SealedDevice, other: SealedDevice, id: String) {
        let device = try SealedDevice()
        let id = try device.note("first", tags: ["tag"], files: files ? [device.file("a file")] : [])
        try await device.synced()
        let other = try device.another()
        try await other.synced()
        try other.edit(id, "theirs")
        try await other.synced()
        try device.edit(id, "mine")
        try await device.synced()
        #expect(try device.conflict(id)?.serverContent == "theirs")
        return (device, other, id)
    }

    /// The same, and the other device has deleted the note since.
    private func withADeletion() async throws -> (device: SealedDevice, other: SealedDevice, id: String) {
        let (device, other, id) = try await inConflict()
        try other.notes.permanentlyDelete(id: id, key: key)
        try await other.synced()
        try await device.synced()
        #expect(try device.conflict(id)?.serverDeletedForGoodAt != nil)
        return (device, other, id)
    }

    private func settle(_ id: String, _ strategy: Strategy, on device: SealedDevice, shown: ConflictInfo? = nil) async throws {
        let held = try device.conflict(id)
        let shown = try #require(shown ?? held)
        #expect(try await device.service.resolveConflict(noteId: id, strategy: strategy, shown: shown))
        #expect(try device.conflict(id) == nil)
        #expect(await device.service.pendingConflicts.isEmpty)
    }

    // MARK: - Two sides under one token

    /// Version 1 gave a note no new hash for the bin, a pin, a lock or the archive, so both sides can have the same. Then the
    /// server sends its own again, as in a full pull or after the app was closed in the middle of a page.
    @Test("A conflict ends with nobody asked, and the phone shows a note that is in the bin everywhere else", arguments: ["bin", "pin", "text", nil])
    func theSameTokenAgain(difference: String?) async throws {
        let (device, other, id) = try await inConflict()
        var own = try #require(try other.stored(id))
        switch difference {
        case "bin": (own.deleted, own.deletedAt, own.localDeletedAt) = (true, own.modifiedAt, own.modifiedAt)
        case "pin": own.pinned = true
        case "text": own.content = try ChangeVault.sealed("mine")
        default: break
        }
        own.needsSync = true
        try device.write { [own] in try own.update($0) }
        let there = device.server.held("note", id, in: device.account)
        for _ in 1...2 {
            device.clock.pass(days: 31)
            try await device.synced()
        }
        guard difference != nil else {
            // Nothing to choose between
            #expect(try device.conflict(id) == nil && device.stored(id)?.needsSync == false && device.text(id) == "theirs")
            return
        }
        #expect(try device.conflict(id)?.serverContent == "theirs" && device.stored(id)?.needsSync == true)
        #expect(device.server.held("note", id, in: device.account)?.rev == there?.rev)

        try await settle(id, .keepLocal, on: device)
        for each in [device, other, device] { try await each.synced() }
        let (mine, theirs) = (try #require(try device.stored(id)), try #require(try other.stored(id)))
        #expect((mine.deleted, mine.pinned) == (own.deleted, own.pinned) && (theirs.deleted, theirs.pinned) == (own.deleted, own.pinned))
        #expect(try device.text(id) == other.text(id) && mine.contentHash == theirs.contentHash)
    }

    // MARK: - From one end to the other

    /// Both devices end with the same, and nobody is asked again.
    @Test(arguments: [Strategy.keepLocal, .keepServer, .keepBoth])
    func aSettledConflictStaysSettled(strategy: Strategy) async throws {
        let (device, other, id) = try await inConflict(files: true)
        try await settle(id, strategy, on: device)
        for each in [device, other, device] { try await each.synced() }

        let kept = strategy == .keepLocal ? "mine" : "theirs"
        for each in [device, other] {
            #expect(try each.text(id) == kept && each.conflict(id) == nil && each.stored(id)?.needsSync == false)
            let texts = try each.notes.listActive(key: key).map(\.content)
            #expect(texts.sorted() == (strategy == .keepBoth ? ["mine", "theirs"] : [kept]))
            for note in try each.notes.listActive(key: key) {
                let stored = try #require(try each.stored(note.id))
                let file = try #require(SyncService.decodeAttachments(stored.attachments).first)
                #expect(try each.fileText(file) == "a file")
            }
        }
        // What wasn't kept is in the history
        if strategy != .keepBoth {
            #expect(try other.historyTexts(id).contains(kept == "mine" ? "theirs" : "mine"))
        }
    }

    /// Deleting a note doesn't settle what it waits in. Nobody had decided about the other side, so that isn't lost.
    @Test(arguments: ["for good", "by the clean-up of the bin"])
    func aNoteDeletedInTheMiddleOfAConflictIsBackAsTheOtherSideAndCanBeDeletedAgain(how: String) async throws {
        let (device, other, id) = try await inConflict()
        if how == "for good" {
            try device.notes.permanentlyDelete(id: id, key: key)
        } else {
            // It leaves what isn't sent alone, and that a side of a conflict always is
            try device.notes.softDelete(id: id, key: key)
            #expect(try device.notes.purgeOldDeletedNotes(olderThan: -60, key: key) == 0)
            #expect(try device.stored(id)?.deleted == true)
            try device.notes.permanentlyDelete(id: id, key: key)
        }
        for each in [device, device, other] { try await each.synced() }
        for each in [device, other] {
            #expect(try each.text(id) == "theirs" && each.conflict(id) == nil && each.stored(id)?.needsSync == false)
        }
        #expect(try device.textOnServer(id) == "theirs" && device.deletion(id) == nil)
        #expect(await device.service.pendingConflicts.isEmpty)

        try device.notes.permanentlyDelete(id: id, key: key)
        for each in [device, other] { try await each.synced() }
        #expect(try device.text(id) == nil && device.stored(id) == nil)
        guard case .deletion? = try device.onServer("note", id) else { return #expect(Bool(false), "the server still has it") }
    }

    /// A web client sends what is being typed before it makes a version of it, so the server's side can
    /// be in no history. It is once somebody settles for this one.
    @Test func whatIsSettledAgainstIsInTheHistory() async throws {
        let device = try SealedDevice()
        let id = try device.note("first")
        try await device.synced()
        try device.edit(id, "mine")
        let first = try #require(try device.stored(id)?.syncHash)
        try device.plant(id, "theirs", chain: [SyncKeys.newToken(), first])
        try await device.synced()
        #expect(try !device.historyTexts(id).contains("theirs"))
        try await settle(id, .keepLocal, on: device)
        #expect(try device.text(id) == "mine" && device.historyTexts(id).contains("theirs"))
        let other = try device.another()
        for each in [device, other] { try await each.synced() }
        #expect(try other.historyTexts(id).contains("theirs"))
    }

    /// Another device can have saved more often during a push than a chain holds: then the state before
    /// isn't the next in its chain. Under one token there is one state, on every device.
    @Test func theServersSideIsKeptAsItIsThere() async throws {
        let device = try SealedDevice()
        let id = try device.note("first")
        try await device.synced()
        try device.edit(id, "mine")
        let (accepted, parent) = (SyncKeys.newToken(), SyncKeys.newToken())
        try device.plant(id, "theirs", chain: [SyncKeys.newToken(), accepted, parent]) { ($0.parentHash, $0.syncHash) = (parent, accepted) }
        try await device.synced()
        try await settle(id, .keepServer, on: device)
        guard case .note(let theirs)? = try device.onServer("note", id) else { return #expect(Bool(false)) }
        #expect(theirs.parentHash == parent)
        #expect(try device.stored(id)?.contentHash == theirs.contentHash && device.stored(id)?.parentHash == parent)
    }

    /// The copy that keeps this side has files of its own, and no server had this one.
    @Test func keepingBothLeavesNoFileBehind() async throws {
        let (device, _, id) = try await inConflict()
        let file = try device.file("mine too")
        try device.notes.addAttachment(noteId: id, ref: file, key: key)
        try await settle(id, .keepBoth, on: device)
        let copy = try #require(try device.notes.listActive(key: key).first { $0.id != id }?.attachments.first)
        #expect(try device.fileText(copy) == "mine too" && device.files.listBlobIds() == [copy.data])
    }

    // MARK: - What can't be read

    enum Damage: CaseIterable { case side, all }

    /// Its other side is under a key that this vault doesn't have, or nothing of what is stored opens.
    /// The note would wait for ever if it couldn't be shown.
    @Test(arguments: Damage.allCases) func aConflictThatCannotBeReadCanBeSettledForMine(damage: Damage) async throws {
        let (device, other, id) = try await inConflict()
        try device.spoilConflict(id, damage == .all)
        let reopened = device.reopened()
        let shown = try #require(await reopened.service.pendingConflicts.first)
        #expect(shown.id == id && shown.serverUnreadable && shown.localContent == "mine" && shown.serverContent.isEmpty)
        #expect(shown.allows(.keepLocal) && !shown.allows(.keepServer) && !shown.allows(.keepBoth))

        #expect(try await reopened.service.resolveConflict(noteId: id, strategy: .keepLocal, shown: shown))
        #expect(try await reopened.synced().conflictNoteIds.isEmpty)
        try await other.synced()
        #expect(try other.text(id) == "mine" && reopened.conflict(id) == nil && reopened.stored(id)?.needsSync == false)
        #expect(await reopened.service.pendingConflicts.isEmpty)
    }

    /// What the server has next can be read.
    @Test(arguments: Damage.allCases) func aConflictThatCannotBeReadGetsTheNextSide(damage: Damage) async throws {
        let (device, other, id) = try await inConflict()
        try device.spoilConflict(id, damage == .all)
        try other.edit(id, "theirs, later")
        try await other.synced()
        let reopened = device.reopened()
        #expect(try await reopened.synced().conflictNoteIds == [id])
        let shown = try #require(await reopened.service.pendingConflicts.first)
        #expect(!shown.serverUnreadable && shown.serverContent == "theirs, later")
    }

    /// A deletion has no text that would have to be read, so either can be chosen.
    @Test(arguments: Damage.allCases, [Strategy.keepLocal, .keepServer])
    func aConflictThatCannotBeReadCanEndInADeletion(damage: Damage, strategy: Strategy) async throws {
        let (device, other, id) = try await inConflict()
        try device.spoilConflict(id, damage == .all)
        try other.notes.permanentlyDelete(id: id, key: key)
        try await other.synced()
        let reopened = device.reopened()
        #expect(try await reopened.synced().conflictNoteIds == [id])
        let shown = try #require(await reopened.service.pendingConflicts.first)
        #expect(shown.serverDeletedForGoodAt != nil && !shown.serverUnreadable)
        #expect(try await reopened.service.resolveConflict(noteId: id, strategy: strategy, shown: shown))
        for each in [reopened, other] { try await each.synced() }
        #expect(try reopened.text(id) == (strategy == .keepLocal ? "mine" : "bin: mine"))
        #expect(try reopened.textOnServer(id) == (strategy == .keepLocal ? "mine" : "deleted"))
    }

    // MARK: - As it was shown

    /// The user looks at "theirs", and by the time of the choice there's something else.
    @Test(arguments: [Strategy.keepLocal, .keepServer, .keepBoth, .keepBothDrawings], [false, true])
    func aConflictIsSettledOnlyAsItWasShown(strategy: Strategy, isDeletion: Bool) async throws {
        let (device, other, id) = try await inConflict()
        let shown = try #require(try device.conflict(id))
        if isDeletion { try other.notes.permanentlyDelete(id: id, key: key) } else { try other.edit(id, "theirs, later") }
        try await other.synced()
        try await device.synced()
        let before = try device.row(id)

        await #expect(throws: ConflictResolutionError.changed) {
            try await device.service.resolveConflict(noteId: id, strategy: strategy, shown: shown)
        }

        #expect(try device.row(id) == before && device.notes.listActive(key: key).count == 1)
        let now = try #require(await device.service.pendingConflicts.first)
        #expect(isDeletion ? now.serverDeletedForGoodAt != nil : now.serverContent == "theirs, later")
        // Then it's as good as any
        try await settle(id, .keepLocal, on: device, shown: now)
    }

    /// Another window's service, or a sync that finished after a lock, has it differently.
    @Test func whatIsStoredDecidesAndNotWhatIsInMemory() async throws {
        let (device, _, id) = try await inConflict()
        let shown = try #require(await device.service.pendingConflicts.first)
        var later = shown
        (later.serverContent, later.serverContentHash) = ("theirs, later", "later")
        try ConflictRepository(db: device.db).save(later, key: key)
        await #expect(throws: ConflictResolutionError.changed) {
            try await device.service.resolveConflict(noteId: id, strategy: .keepLocal, shown: shown)
        }
        #expect(await device.service.pendingConflicts.map(\.serverContentHash) == ["later"])

        // Or it's over
        try device.write { try ConflictRepository.remove(noteId: id, in: $0) }
        await #expect(throws: ConflictResolutionError.changed) {
            try await device.service.resolveConflict(noteId: id, strategy: .keepLocal, shown: later)
        }
        #expect(await device.service.pendingConflicts.isEmpty)
        #expect(try device.text(id) == "mine")
    }

    // MARK: - A deletion as the other side

    @Test func keepingADeletionPutsThisSideInTheBin() async throws {
        let (device, other, id) = try await withADeletion()
        let conflict = try #require(try device.conflict(id))
        try await settle(id, .keepServer, on: device)

        let stored = try #require(try device.stored(id))
        #expect(try device.text(id) == "bin: mine" && stored.deletedElsewhere && !stored.needsSync)
        #expect(stored.contentHash == conflict.serverContentHash && stored.syncHash == conflict.serverContentHash)
        #expect(try !device.history(id).contains { $0.contentHash == conflict.serverContentHash })
        let pushed = try await device.pushed { for each in [device, other, device] { try await each.synced() } }
        #expect(pushed.isEmpty)
        #expect(try device.text(id) == "bin: mine" && device.textOnServer(id) == "deleted")

        // It can be got back, with its history
        try device.notes.restore(id: id, key: key)
        for each in [device, other] { try await each.synced() }
        #expect(try other.text(id) == "mine" && other.historyTexts(id).contains("first"))
    }

    /// What the editor couldn't save is part of this side.
    @Test func theUnsavedEditGoesIntoTheBinToo() async throws {
        let (device, _, id) = try await withADeletion()
        var edit = NoteEditorFields(note: try #require(try device.notes.get(id: id, key: key)))
        edit.content = "not saved"
        #expect(try await device.service.resolveConflict(noteId: id, strategy: .keepServer, unsavedEdit: edit))
        #expect(try device.text(id) == "bin: not saved" && device.historyTexts(id).contains("mine"))
        #expect(try device.stored(id)?.needsSync == false)
    }

    /// There's nothing for a second note to hold.
    @Test(arguments: [Strategy.keepLocal, .keepBoth, .keepBothDrawings])
    func keepingThisSideOutlivesADeletion(strategy: Strategy) async throws {
        let (device, other, id) = try await withADeletion()
        let conflict = try #require(try device.conflict(id))
        #expect(!conflict.offersBothDrawings)
        try await settle(id, strategy, on: device)

        #expect(try device.notes.listActive(key: key).map(\.content) == ["mine"])
        let token = try #require(conflict.serverContentHash)
        #expect(try #require(try device.stored(id)?.hashChain).contains(token))
        #expect(try !device.history(id).contains { $0.contentHash == conflict.serverContentHash })
        for each in [device, other] { try await each.synced() }
        #expect(try other.notes.listActive(key: key).map(\.content) == ["mine"])
        // The server had dropped the versions with the note
        #expect(try other.historyTexts(id).contains("first"))
    }

    // MARK: - What can't be read

    /// Kept, it would be sent without that part, and be gone everywhere.
    @Test(arguments: ["tags", "extra", "attachments"], [Strategy.keepLocal, .keepBoth])
    func aSideWithSomethingUnreadableIsNotKept(what: String, strategy: Strategy) async throws {
        let (device, _, id) = try await inConflict(files: true)
        let garbage = switch what {
        case "tags": try ChangeVault.sealed("[not a list")
        case "extra": "garbage"
        default: "[{"
        }
        try device.write { try $0.execute(sql: "UPDATE notes SET \(what) = ? WHERE id = ?", arguments: [garbage, id]) }
        let before = try device.row(id)

        await #expect(throws: ConflictResolutionError.unreadable) {
            try await device.service.resolveConflict(noteId: id, strategy: strategy)
        }

        #expect(try device.row(id) == before && device.conflict(id) != nil)
        #expect(try device.read { try NoteRecord.fetchCount($0) } == 1)
        // The other side mends it
        try await settle(id, .keepServer, on: device)
        #expect(try device.text(id) == "theirs")
    }

    // MARK: - Its own deletion

    /// The note is deleted here while the user looks at the conflict, and that deletion goes.
    /// Whether it got through or not, the server's side comes back to stay.
    @Test(arguments: ["not sent", "on its way", "sent"])
    func keepingTheServersSideOutlivesAnOwnDeletion(when: String) async throws {
        let (device, other, id) = try await inConflict()
        try device.notes.permanentlyDelete(id: id, key: key)
        if when != "not sent" {
            // The server's side is an older one by now, and the deletion is built on what it has
            let token = try #require(try device.deletion(id)?.token)
            let waiting = try #require(await device.service.pendingConflicts.first)
            try device.plantDeletion(id, chain: [token] + (waiting.serverHashChain ?? []))
            if when == "sent" { try device.write { try $0.execute(sql: "UPDATE note_deletions SET sent = 1") } }
        }
        #expect(try await device.service.resolveConflict(noteId: id, strategy: .keepServer))
        #expect(try device.deletion(id) == nil && device.text(id) == "theirs")
        for each in [device, other, device] { try await each.synced() }
        #expect(try device.text(id) == "theirs" && other.text(id) == "theirs" && device.textOnServer(id) == "theirs")
    }
}
