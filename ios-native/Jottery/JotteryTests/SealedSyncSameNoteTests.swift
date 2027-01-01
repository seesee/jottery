import Foundation
import GRDB
import Testing

@testable import Jottery

/// A note that this device and another have made the same of. There is nothing to choose between, so the server's is
/// taken and nobody is asked, but what only this device has of it still has to get there.
@Suite(.lettingGo) struct SealedSyncSameNoteTests {
    private let key = SealedDevice.key

    /// The server gets the same note from another device, at another time.
    private func sendsTheSame(
        _ id: String, _ device: SealedDevice, as name: String = "alike", over before: [String] = [],
        _ change: (inout NoteRecord) throws -> Void = { _ in }
    ) throws {
        var note = try #require(try device.stored(id))
        let chain = [SealedDevice.hash(name)] + before
        (note.contentHash, note.parentHash, note.hashChain) = (chain[0], chain.dropFirst().first, try NoteRecord.encoded(chain))
        // What was accepted from this device isn't the other's to say
        (note.syncHash, note.needsSync) = (note.parentHash, false)
        note.modifiedAt = "2026-05-20T10:00:00.000Z"
        try change(&note)
        device.server.plant(WireItem(try device.items.outgoing(note).item), in: device.account)
    }

    private func sent(_ file: AttachmentRef, _ device: SealedDevice) -> Int {
        device.server.requests.count { $0.method == "PUT" && $0.path.contains(file.id) }
    }

    private func isOnServer(_ file: AttachmentRef, _ device: SealedDevice) -> Bool {
        device.server.vault(of: device.account).blobs[file.id] != nil
    }

    /// As a sync leaves a file, or a file that the server has removed since.
    private func wasSent(_ file: AttachmentRef, _ device: SealedDevice) throws {
        try device.write { try $0.execute(sql: "UPDATE attachments SET uploaded = 1 WHERE id = ?", arguments: [file.data]) }
    }

    private func waits(_ id: String, _ device: SealedDevice, with side: String = "other", over before: [String] = []) throws {
        try device.oldConflict(id, with: "another text", hash: side)
        var conflict = try #require(try device.conflict(id))
        let joining = try #require(try device.read(SyncRepository.joining))
        (conflict.serverKeyId, conflict.serverGeneration) = (joining.keyId, joining.generation)
        conflict.serverHashChain = [SealedDevice.hash(side)] + before
        try device.write { try ConflictRepository.save(conflict, sealed: ConflictRepository.sealed(conflict, key: key), in: $0) }
    }

    enum Before: CaseIterable, Sendable { case neverSent, removedByTheServer, inAConflict, inAConflictAndRemoved }

    /// Whoever pushes a note is told which of its files the server lacks, and this one isn't pushed.
    @Test("A file that only this device holds is lost to the others if its note is the same on both sides", arguments: Before.allCases)
    func aFileOnlyHereGoesUp(_ before: Before) async throws {
        let device = try SealedDevice()
        let file = try device.file("only here")
        let id = try device.note("the same", files: [file])
        if before == .inAConflict || before == .inAConflictAndRemoved { try waits(id, device) }
        if before == .removedByTheServer || before == .inAConflictAndRemoved { try wasSent(file, device) }
        try sendsTheSame(id, device)

        let outcome = try await device.synced()
        #expect(outcome.conflictNoteIds.isEmpty && outcome.lostByServer.isEmpty)
        #expect(try device.conflict(id) == nil)
        let note = try #require(try device.stored(id))
        #expect(note.contentHash == SealedDevice.hash("alike") && !note.isMarkedUnsent)
        #expect(Date(iso8601: note.modifiedAt) == Date(iso8601: "2026-05-20T10:00:00.000Z"))
        #expect(isOnServer(file, device) && sent(file, device) == 1)
        #expect(try device.fileText(file) == "only here")
        try await device.synced()
        #expect(sent(file, device) == 1)
    }

    /// The server was known to have it, and that is what the tidying up goes by. As the note waited, no step of its
    /// history names the file either.
    @Test("A file that only this device holds is removed here before the server has it")
    func aFileOnlyHereStays() async throws {
        let device = try SealedDevice()
        let file = try device.file("only here")
        let id = try device.note("the same", files: [file])
        try waits(id, device)
        try wasSent(file, device)
        try sendsTheSame(id, device)
        // It doesn't get through, and meanwhile another device takes the file out of the note
        device.server.change { $0.before = { $0.method == "PUT" ? .failure(.networkConnectionLost) : nil } }
        try await device.syncing()
        try sendsTheSame(id, device, as: "without", over: [SealedDevice.hash("alike")]) { $0.attachments = "[]" }
        try await device.syncing()
        #expect(try device.stored(id)?.attachments == "[]" && device.conflict(id) == nil)
        #expect(try device.fileText(file) == "only here")
    }

    /// Looks at the store after every transaction, as an app closed right then would leave it.
    private final class EachCommit: TransactionObserver, @unchecked Sendable {
        private let look: (Database) throws -> Bool
        private(set) var wasWrong = false
        private(set) var count = 0
        init(_ look: @escaping (Database) throws -> Bool) { self.look = look }
        func observes(eventsOfKind eventKind: DatabaseEventKind) -> Bool { true }
        func databaseDidChange(with event: DatabaseEvent) {}
        func databaseDidRollback(_ db: Database) {}
        func databaseDidCommit(_ db: Database) {
            count += 1
            if (try? look(db)) != true { wasWrong = true }
        }
    }

    /// Nothing says later that the file is still to be sent: the note is as the server has it.
    @Test("The app is closed between taking the note and marking its file, and the file never goes up")
    func theFileIsMarkedAsTheNoteIsTaken() async throws {
        let device = try SealedDevice()
        let file = try device.file("only here")
        let id = try device.note("the same", files: [file])
        try waits(id, device)
        try wasSent(file, device)
        try sendsTheSame(id, device)
        let watch = EachCommit { db in
            guard try NoteRecord.fetchOne(db, key: id)?.contentHash == SealedDevice.hash("alike") else { return true }
            return try Bool.fetchOne(db, sql: "SELECT uploaded = 0 FROM attachments WHERE id = ?", arguments: [file.data]) == true
        }
        device.server.change { $0.before = { $0.method == "PUT" ? .failure(.networkConnectionLost) : nil } }
        device.db.dbPool.add(transactionObserver: watch, extent: .databaseLifetime)
        try await device.syncing()
        #expect(try device.stored(id)?.contentHash == SealedDevice.hash("alike"))
        #expect(watch.count > 0 && !watch.wasWrong)
    }

    /// `isLost`: the server once had them, and lost them with the note. Nothing on the other side says that it knew ours.
    @Test("Steps of the history that only this device has never reach the others", arguments: [false, true])
    func stepsOnlyHereGoUp(isLost: Bool) async throws {
        let device = try SealedDevice()
        let id = try device.note("a step")
        try await device.synced()
        let first = try #require(try device.stored(id)?.contentHash)
        try device.write { db in
            try VersionRepository.createVersion(from: #require(try NoteRecord.fetchOne(db, key: id)), reason: "sync", key: key, in: db)
        }
        if isLost {
            try await device.synced()
            device.server.vault(of: device.account) { $0.items = [:] }
        }
        try device.edit(id, "the same")
        try sendsTheSame(id, device, over: isLost ? [] : [first])
        try await device.synced()
        #expect(try device.conflict(id) == nil && device.stored(id)?.contentHash == SealedDevice.hash("alike"))
        let other = try device.another()
        try await other.synced()
        #expect(try other.text(id) == "the same")
        #expect(try other.historyTexts(id).contains("a step"))
    }

    /// The server's side was built on the one that waits, which this device already knows, as from another's backup.
    @Test("Somebody is asked to choose between two sides that are the same")
    func aWaitingConflictEnds() async throws {
        let device = try SealedDevice()
        let id = try device.note("the same")
        let (theirs, side) = (SealedDevice.hash("alike"), SealedDevice.hash("other"))
        try device.write { db in
            var note = try #require(try NoteRecord.fetchOne(db, key: id))
            note.hashChain = try NoteRecord.encoded([try #require(note.contentHash), theirs, side])
            try note.update(db)
        }
        try waits(id, device)
        try sendsTheSame(id, device, over: [side])
        try await device.synced()
        #expect(try device.conflict(id) == nil && device.stored(id)?.contentHash == theirs)
        // The side that nobody chose was built on, so a device knew it
        #expect(try device.historyTexts(id).isEmpty)
    }

    /// The exception through the store: each case is held, met by the server's, and looked at.
    @Test("This side of a conflict counts as built on the other one, which nobody was asked about", arguments: PullRulesFixture.openConflict)
    func setsTheSidesApartAsTheFixtureDoes(_ item: PullRulesFixture.OpenConflict) throws {
        let (own, theirs) = try item.bodies()
        #expect(PullRules.isSameNote(own, theirs) == item.isOver)
        // The same note is no conflict, so nothing is stored that could be set apart
        guard !item.isOver else { return #expect(item.becomes == nil) }
        let held = ChainItem(contentHash: item.local.token, hashChain: item.local.chain)
        let side = Chain.apart(held, from: item.otherSide.chain, with: "new")
        #expect(side.map { .init(token: $0.revision.contentHash, chain: $0.revision.hashChain) } == item.becomes)
    }

    @Test("What the other side of a conflict had is gone without a trace, or kept twice", arguments: PullRulesFixture.replacedSide)
    func keepsTheReplacedSideAsTheFixtureDoes(_ item: PullRulesFixture.ReplacedSide) {
        let kept = PullRules.keeping(
            otherSide: item.otherSide, stoodForTwo: item.stoodForTwo, under: item.remote.chain, isElsewhere: item.contentsIn != .nowhere
        )
        #expect((kept != .not) == item.isKept)
        // Under the server's token nobody would look for another text
        #expect(kept != .underItsToken || !item.remote.chain.contains(item.otherSide))
    }

    @Test("The same note is judged otherwise than on the other clients", arguments: PullRulesFixture.sameNote)
    func asTheFixtureHasIt(_ item: PullRulesFixture.SameNote) async throws {
        let (own, theirs) = try item.bodies()
        #expect(PullRules.decide(local: item.local, remote: item.remote) == .conflict) // or the exception wouldn't come into it
        #expect(PullRules.isSameNote(own, theirs) == (item.action == .take))

        guard case .live(_, let chain, let isUnsent, let onlyBinned, let deletedElsewhere) = item.local else { return }
        let device = try SealedDevice()
        var held = try device.items.note(from: own, held: nil, at: device.clock.now.iso8601)
        (held.syncHash, held.needsSync) = (chain.dropFirst().first.map(SealedDevice.hash), isUnsent)
        (held.onlyBinned, held.deletedElsewhere) = (onlyBinned, deletedElsewhere)
        try device.write { try held.insert($0) }
        device.server.plant(WireItem(try device.items.seal(.note(theirs), kind: .note, id: theirs.id).item), in: device.account)
        let outcome = try await device.synced()
        let note = try #require(try device.stored(own.id))
        #expect(outcome.conflictNoteIds == (item.action == .conflict ? [own.id] : []))
        #expect(try (device.conflict(own.id) != nil) == (item.action == .conflict))
        #expect(note.contentHash == (item.action == .take ? theirs : own).contentHash && note.isMarkedUnsent == (item.action == .conflict))
        // The dates are the server's then
        if item.action == .take { #expect(Date(iso8601: note.createdAt) == Date(iso8601: theirs.createdAt)) }
    }
}
