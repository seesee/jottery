import CryptoKit
import Foundation
import GRDB
import Testing

@testable import Jottery

/// A sync that can't do one thing still does the others: a file never stops the notes, and what
/// can't be sent never stops what comes.
struct SealedSyncGoesOnTests {
    private let key = SealedDevice.key
    typealias Reply = FakeSealedServer.Reply

    struct Setback: Sendable, CustomTestStringConvertible {
        let testDescription: String
        let reply: Reply
        let stop: SealedSyncStop

        static let passing = [
            Setback(testDescription: "500", reply: .status(500), stop: .serverFault),
            Setback(testDescription: "time-out", reply: .failure(.timedOut), stop: .timedOut(retryAfter: nil)),
            Setback(testDescription: "lost", reply: .failure(.networkConnectionLost), stop: .connectionLost),
            Setback(testDescription: "busy", reply: .status(503, headers: ["Retry-After": "7"]), stop: .busy(retryAfter: 7)),
            Setback(testDescription: "nonsense", reply: .status(200, "{"), stop: .unreadableReply),
        ]
        static let ofTheAccount = [
            Setback(testDescription: "disabled", reply: FakeSealedServer.refuse(403), stop: .disabled),
            Setback(testDescription: "switched off", reply: FakeSealedServer.refuse(403, "sealed_sync_off"), stop: .switchedOff),
            Setback(testDescription: "moved", reply: FakeSealedServer.refuse(409, "vault_changed"), stop: .moving),
        ]
    }

    /// A device with two notes, and "theirs" of another on the server that it hasn't seen.
    private func device(files: Int = 0) async throws -> (device: SealedDevice, files: [AttachmentRef], notes: [String], theirs: String) {
        let other = try SealedDevice()
        let theirs = try other.note("theirs")
        try await other.synced()
        let device = try other.another()
        let files = try (0..<files).map { try device.file("file \($0)") }
        return (device, files, [try device.note("one", files: files), try device.note("two")], theirs)
    }

    private static func file(_ request: FakeSealedServer.Request) -> String? {
        request.path.split(separator: "/").last?.split(separator: "?").first.map(String.init)
    }

    private func puts(_ device: SealedDevice) -> [String] {
        device.server.requests.filter { $0.method == "PUT" }.compactMap(Self.file)
    }

    // MARK: - Files

    // Any 200 says that it has the file
    @Test(arguments: Setback.passing.dropLast())
    func aFileThatFailsStopsNothingElse(setback: Setback) async throws {
        let (device, files, notes, theirs) = try await device(files: 2)
        device.server.change { $0.before = { $0.method == "PUT" && $0.path.contains(files[0].id) ? setback.reply : nil } }
        let outcome = try await device.syncing()
        #expect(outcome.stop == setback.stop && outcome.heldBack.isEmpty)
        #expect(try device.textOnServer(notes[0]) == "one" && device.textOnServer(notes[1]) == "two" && device.text(theirs) == "theirs")
        // A busy server is asked for nothing more of the kind
        #expect((device.server.vault(of: device.account).blobs[files[1].id] == nil) == (setback.testDescription == "busy"))
        // Left for this sync, though the server named it as missing
        #expect(puts(device).filter { $0 == files[0].id }.count == 1)

        device.server.change { $0.before = { _ in nil } }
        // Reopened, as the app leaves a busy server alone for as long as it asked for
        try await device.reopened().synced()
        #expect(device.server.vault(of: device.account).blobs[files[0].id] != nil)
    }

    /// Then it isn't one file, and no other is tried. If the line is gone, the next request says so.
    @Test func afterTwoFilesInARowTheRestWait() async throws {
        let (device, files, notes, theirs) = try await device(files: 6)
        device.server.change { $0.before = { $0.method == "PUT" ? .status(500) : nil } }
        let before = device.server.requests.count
        #expect(try await device.syncing().stop == .serverFault)
        let requests = device.server.requests.dropFirst(before)
        // Two before the notes, and two of those that the server then names as missing
        #expect(requests.prefix { $0.name != "v2/sync/push" }.count { $0.method == "PUT" } == 2)
        #expect(Set(puts(device).prefix(2)) == Set(files.prefix(2).map(\.id)))
        #expect(puts(device).count == 4 && Set(puts(device)).count == 4)
        #expect(try device.textOnServer(notes[0]) == "one" && device.text(theirs) == "theirs")
    }

    @Test(arguments: Setback.ofTheAccount)
    func whatConcernsTheAccountStopsTheSyncAtAFile(setback: Setback) async throws {
        let (device, _, notes, theirs) = try await device(files: 2)
        device.server.change { $0.before = { $0.method == "PUT" ? setback.reply : nil } }
        #expect(try await device.syncing().stop == setback.stop)
        #expect(puts(device).count == 1)
        #expect(try device.textOnServer(notes[0]) == nil && device.text(theirs) == nil)
    }

    /// However it ends: three in a row hold it back.
    @Test func threeFailuresInARowHoldAFileBack() async throws {
        let (device, files, _, _) = try await device(files: 1)
        for reply in [Reply.status(500), .failure(.timedOut)] {
            device.server.change { $0.before = { $0.method == "PUT" ? reply : nil } }
            #expect(try await device.reopened().syncing().heldBack.isEmpty)
        }
        device.server.change { $0.before = { $0.method == "PUT" ? .failure(.networkConnectionLost) : nil } }
        #expect(try await device.reopened().syncing().heldBack.map(\.id) == files.map(\.id))
        try await device.synced()
        #expect(puts(device).count == 3)
    }

    /// It asks for all of them to be left alone, and says nothing about this one.
    /// It isn't understood, which counts like a failure. A refusal of another file is an answer too:
    /// the line is there.
    @Test(arguments: [413, 507]) func aRefusalCountsAnUploadThatWasLostBeforeIt(status: Int) async throws {
        let device = try SealedDevice()
        let (lost, refused) = (try device.file("lost"), try device.file("refused"))
        for file in [lost, refused] { try device.note("text", files: [file]) }
        for turn in 1...3 {
            device.server.change { $0.before = { request in
                guard request.method == "PUT" else { return .failure(.networkConnectionLost) }
                return request.path.contains(lost.id) ? .status(404) : FakeSealedServer.refuse(status, "storage_quota_exceeded")
            } }
            // Only the files are asked about
            let vault = device.server.requests.count
            device.server.change { state in
                let files = state.before
                state.before = { $0.name == "v2/vault" ? nil : files($0) }
            }
            try device.write { try $0.execute(sql: "DELETE FROM sealed_held_back WHERE id = ?", arguments: [refused.id]) }
            let outcome = try await device.reopened().syncing()
            #expect(outcome.heldBack.contains { $0.id == lost.id && $0.reason == "connectionLost" } == (turn == 3))
            #expect(device.server.requests.dropFirst(vault).count { $0.method == "PUT" } == 2)
        }
    }

    /// Deletions alone don't say whether the server makes sense, so the notes still go.
    @Test func deletionsThatAreCalledBadDoNotStopTheNotes() async throws {
        let device = try SealedDevice()
        let gone = try (0..<2).map { try device.note("\($0)") }
        try await device.synced()
        for id in gone { try device.notes.permanentlyDelete(id: id, key: key) }
        device.server.change { $0.isBad = { $0.gone } }
        var outcome = try await device.syncing()
        #expect(outcome.stop == .unreadableReply && outcome.heldBack.isEmpty)

        let id = try device.note("good")
        outcome = try await device.synced()
        #expect(try device.textOnServer(id) == "good" && Set(outcome.heldBack.map(\.id)) == Set(gone))
    }

    /// But it isn't sent everything there is, one item after another, to be told that each is bad.
    @Test func nothingMoreIsSentToAServerThatTakesNothing() async throws {
        let device = try SealedDevice()
        let ids = try (0..<6).map { try device.note("\($0)" + String(repeating: "x", count: 2_000_000)) }
        device.server.change { $0.isBad = { _ in true } }
        var outcome: SealedSyncOutcome?
        let sent = try await device.pushed { outcome = try await device.syncing() }
        #expect(outcome?.stop == .unreadableReply)
        #expect(sent.contains("note \(ids[0])") && !sent.contains("note \(ids[5])"))
    }

    /// The pull that follows brings the item, but it says nothing about the push.
    @Test func whatWentWrongWithAPushOutlivesAPull() async throws {
        let device = try SealedDevice()
        let id = try device.note("good")
        try await device.synced()
        let head = try #require(device.server.held("note", id, in: device.account))
        try device.edit(id, "mine")
        try device.write { try SyncRepository.recordUnverified(kind: "note", id: id, rev: "", reason: "noHead", in: $0) }
        // Not pushed in this sync, but pulled
        device.server.plant(head, in: device.account)
        device.server.change { $0.before = { $0.name == "v2/sync/push" ? .status(500) : nil } }
        #expect(try await device.syncing().unverified.map(\.reason) == ["noHead"])
        device.server.change { $0.before = { _ in nil } }
        #expect(try await device.synced().unverified.isEmpty)
    }

    /// A version can come before its note, and the pull end between the two.
    @Test func aBadVersionIsRememberedUntilItsNoteComes() async throws {
        let device = try SealedDevice()
        let id = UUID().uuidString.lowercased(), version = UUID().uuidString.lowercased()
        try device.plant(version: "before", key: version, of: id)
        device.server.vault(of: device.account) { $0.items["version \(version)"]?.item.data = WireItem.bytes(100) }
        for _ in 0..<2 { #expect(try await device.synced().unverified.map(\.id) == [version]) }
        let token = SyncKeys.newToken()
        try device.plant(id, "text", chain: [token])
        #expect(try await device.synced().unverified.map(\.id) == [version])
        try device.plantDeletion(id, chain: [SyncKeys.newToken(), token])
        #expect(try await device.synced().unverified.isEmpty)
    }

    /// The first request decides, and all of it: what comes after the bad ones may be good.
    @Test func aRequestThatStartsWithBadItemsIsJudgedWhole() async throws {
        let device = try SealedDevice()
        let ids = try (0..<8).map { try device.search("\($0)") }
        device.server.change { $0.isBad = { ids.prefix(3).contains($0.id) } }
        let outcome = try await device.synced()
        #expect(Set(outcome.heldBack.map(\.id)) == Set(ids.prefix(3)) && outcome.pushed == 5)
    }

    /// The bad ones fill a request, so nothing more is handed out until it has been judged.
    @Test func whatComesAfterARequestOfBadItemsGoesUpToo() async throws {
        let device = try SealedDevice()
        let ids = try (0..<1020).map { try device.search("\($0)") }
        let bad = Set(ids.prefix(1000))
        device.server.change { $0.isBad = { bad.contains($0.id) } }
        let outcome = try await device.synced()
        #expect(outcome.pushed == 20 && outcome.heldBack.count == 1000)
        #expect(try ids.suffix(20).allSatisfy { try device.storedSearch($0)?.needsSync == false })
    }

    /// Deletions go first and alone, so nothing had been taken yet when theirs ended early.
    @Test func whatComesAfterARequestOfBadDeletionsGoesUpToo() async throws {
        let device = try SealedDevice()
        let ids = (0..<1025).map { _ in UUID().uuidString.lowercased() }
        try device.write { db in
            for id in ids { try Self.unsentDeletion(id).insert(db) }
        }
        let note = try device.note("good")
        let bad = Set(ids.prefix(1005))
        device.server.change { $0.isBad = { bad.contains($0.id) } }
        let outcome = try await device.synced()
        #expect(try device.textOnServer(note) == "good" && outcome.heldBack.count == bad.count)
        #expect(Set(try device.sync.deletions().filter { !$0.sent }.map(\.id)) == bad)
        // Those wait for a day, and nothing goes round
        #expect(try await device.requests { try await device.synced() } == ["v2/vault", "v2/sync/pull"])
    }

    private static func unsentDeletion(_ id: String) throws -> DeletionRecord {
        let token = SyncKeys.newToken()
        return DeletionRecord(
            kind: "note", id: id, deletedAt: "2026-05-03T10:00:00.000Z", token: token, chain: try NoteRecord.encoded([token])
        )
    }

    /// Several are called bad, and then the push ends for something else.
    @Test func whatIsCalledBadBeforeThePushFailsIsForgotten() async throws {
        let (device, files, _, theirs) = try await device(files: 2)
        device.server.change { $0.before = { request in
            if request.method == "PUT" { return FakeSealedServer.refuse(400) }
            return request.name == "v2/sync/push" ? .status(500) : nil
        } }
        let outcome = try await device.syncing()
        #expect(outcome.stop == .serverFault && outcome.heldBack.isEmpty && puts(device).count == files.count)
        #expect(try device.sync.heldBackItems().isEmpty && device.text(theirs) == "theirs")
    }

    /// Whether everything has come is a thing of its own.
    @Test func theOutcomeSaysWhetherAllWasPulled() async throws {
        let (device, _, notes, _) = try await device()
        device.server.change { $0.before = { $0.name == "v2/sync/push" ? .status(500) : nil } }
        var outcome = try await device.syncing()
        #expect(outcome.stop == .serverFault && outcome.hasPulled)

        device.server.change { $0.before = { $0.name == "v2/sync/pull" ? .status(500) : nil } }
        outcome = try await device.syncing()
        #expect(outcome.stop == .serverFault && !outcome.hasPulled)

        // A later round can fail, but the first has got everything
        device.server.change { $0.before = { _ in nil } }
        try await device.synced()
        let other = try device.another()
        try await other.synced()
        try other.edit(notes[0], "theirs")
        try await other.synced()
        try device.plantDeletion(notes[1], chain: [SyncKeys.newToken()])
        try device.edit(notes[1], "goes on")
        let before = device.server.requests.count
        device.server.change { $0.before = { [server = device.server] request in
            let pulls = server.requests.dropFirst(before).count { $0.name == "v2/sync/pull" }
            return request.name == "v2/sync/pull" && pulls > 1 ? .status(500) : nil
        } }
        outcome = try await device.syncing()
        #expect(outcome.stop == .serverFault && outcome.hasPulled)
    }

    /// Of all that passes, a full account is what the user can do something about.
    @Test func aFullAccountIsToldBeforeAnythingThatPasses() async throws {
        let (device, _, _, _) = try await device(files: 1)
        device.server.change { $0.before = { request in
            if request.method == "PUT" { return FakeSealedServer.refuse(507, "storage_quota_exceeded") }
            return request.name == "v2/sync/pull" ? .status(503, headers: ["Retry-After": "7"]) : nil
        } }
        let outcome = try await device.syncing()
        #expect(outcome.stop == .overQuota && !outcome.hasPulled && outcome.requestedWait == 7)
        // And it's left alone for as long as it asked
        let requests = device.server.requests.count
        _ = try? await device.service.sync()
        #expect(device.server.requests.count == requests)
        // But what doesn't pass comes first
        device.server.change { $0.before = { request in
            if request.method == "PUT" { return FakeSealedServer.refuse(507, "storage_quota_exceeded") }
            return request.name == "v2/sync/pull" ? .failure(.notConnectedToInternet) : nil
        } }
        // The file isn't tried again for a day
        device.clock.pass(days: 2)
        #expect(try await device.reopened().syncing().stop == .overQuota)
        device.clock.pass(days: 2)
        device.server.change { $0.before = { request in
            if request.method == "PUT" { return FakeSealedServer.refuse(507, "storage_quota_exceeded") }
            return request.name == "v2/sync/pull" ? FakeSealedServer.refuse(403) : nil
        } }
        #expect(try await device.reopened().syncing().stop == .disabled)
    }

    @Test func aBusyServerIsNoFaultOfTheFile() async throws {
        let (device, _, _, _) = try await device(files: 1)
        device.server.change { $0.before = { $0.method == "PUT" ? .status(429) : nil } }
        for _ in 0..<4 { #expect(try await device.reopened().syncing().heldBack.isEmpty) }
        #expect(puts(device).count == 4)
    }

    /// Nor is it asked for anything else that can wait: no other file, and no pull if the next
    /// request is answered likewise.
    @Test(arguments: [false, true])
    func aServerThatStaysBusyIsLeftAlone(staysBusy: Bool) async throws {
        let (device, _, notes, theirs) = try await device(files: 3)
        device.server.change { $0.before = { request in
            request.method == "PUT" || staysBusy && request.name == "v2/sync/push"
                ? .status(503, headers: ["Retry-After": "7"]) : nil
        } }
        #expect(try await device.syncing().stop == .busy(retryAfter: 7))
        #expect(puts(device).count == 1)
        #expect(try device.textOnServer(notes[0]) == (staysBusy ? nil : "one") && device.text(theirs) == (staysBusy ? nil : "theirs"))
    }

    @Test func aFileGoesUpOnceInASync() async throws {
        let (device, files, notes, _) = try await device(files: 1)
        // It loses it as soon as it has it
        device.server.change { $0.after = { [server = device.server, account = device.account] request, _ in
            if request.method == "PUT" { server.vault(of: account) { $0.blobs = [:] } }
            return nil
        } }
        try await device.synced()
        #expect(puts(device) == [files[0].id])
        #expect(try device.stored(notes[0])?.needsSync == false && device.files.getBlobToUpload(id: files[0].data) != nil)
        try await device.synced()
        #expect(puts(device).count == 2)
    }

    // MARK: - The push

    @Test(arguments: Setback.passing)
    func aPushThatEndsEarlyDoesNotStopThePull(setback: Setback) async throws {
        let (device, _, notes, theirs) = try await device()
        device.server.change { $0.before = { $0.name == "v2/sync/push" ? setback.reply : nil } }
        #expect(try await device.syncing().stop == setback.stop)
        #expect(try device.text(theirs) == "theirs" && device.stored(notes[0])?.needsSync == true)
        #expect(device.server.requests.count { $0.name == "v2/sync/push" && $0.apiKey == device.account.apiKey } == 1)
    }

    @Test(arguments: Setback.ofTheAccount)
    func whatConcernsTheAccountStopsAtThePush(setback: Setback) async throws {
        let (device, _, _, theirs) = try await device()
        device.server.change { $0.before = { $0.name == "v2/sync/push" ? setback.reply : nil } }
        #expect(try await device.syncing().stop == setback.stop)
        #expect(try device.text(theirs) == nil)
    }

    /// Two bad items and nothing new to say would otherwise keep every change of the others away.
    @Test func aPushOfNothingButBadItemsDoesNotStopThePull() async throws {
        let (device, _, notes, theirs) = try await device()
        device.server.change { $0.isBad = { notes.contains($0.id) || $0.kind == "version" } }
        let outcome = try await device.syncing()
        #expect(outcome.stop == .unreadableReply && outcome.heldBack.isEmpty)
        #expect(try device.text(theirs) == "theirs")
    }

    /// That a pull is answered doesn't say whose fault it was. The user still hears of the item.
    @Test func aServerThatRefusesEveryFileIsNotUnderstoodEither() async throws {
        let (device, _, _, theirs) = try await device(files: 2)
        try await device.synced()
        // The notes are there, so there's nothing else to go up
        try device.write { try $0.execute(sql: "UPDATE attachments SET uploaded = 0") }
        device.server.change { $0.before = { $0.method == "PUT" ? FakeSealedServer.refuse(400) : nil } }
        let outcome = try await device.syncing()
        #expect(outcome.stop == .unreadableReply && outcome.heldBack.isEmpty)
        #expect(try device.sync.heldBackItems().isEmpty && device.text(theirs) == "theirs")
    }

    @Test func aBadItemIsHeldBackOnlyOnceTheServerTakesSomething() async throws {
        let device = try SealedDevice()
        let id = try device.search("bad")
        device.server.change { $0.isBad = { $0.id == id } }
        for _ in 0..<2 {
            var outcome: SealedSyncOutcome?
            #expect(try await device.pushed { outcome = try await device.synced() } == ["search \(id)"])
            #expect(outcome?.heldBack.map(\.id) == [id])
            #expect(try device.sync.heldBackItems().isEmpty)
        }
        try device.note("good")
        try await device.synced()
        #expect(try device.sync.heldBackItems().map(\.id) == [id])
    }

    // MARK: - Files that come

    @Test(arguments: Setback.passing.dropLast())
    func aFileThatCannotBeFetchedDoesNotKeepTheOthersAway(setback: Setback) async throws {
        let (device, files, notes, _) = try await device(files: 3)
        try await device.synced()
        let other = try device.another()
        let gets: @Sendable () -> [String] = {
            other.server.requests.filter { $0.method == "GET" && $0.apiKey == other.account.apiKey && $0.path.contains("blobs") }
                .compactMap(Self.file)
        }
        other.server.change { $0.before = { $0.method == "GET" && $0.path.contains(files[0].id) ? setback.reply : nil } }
        let outcome = try await other.syncing()
        #expect(outcome.stop == setback.stop && outcome.lackingFiles.isEmpty)
        #expect(try other.text(notes[0]) == "one")
        // A busy server is asked for nothing more of the kind
        let isBusy = setback.testDescription == "busy"
        #expect(try files.map { try other.fileText($0) } == (isBusy ? [nil, nil, nil] : [nil, "file 1", "file 2"]))

        // Two in a row are taken for the server. The next time those come last
        try other.write { try $0.execute(sql: "DELETE FROM attachments") }
        other.server.change { $0.before = { request in
            request.method == "GET" && files.prefix(2).contains { request.path.contains($0.id) } ? setback.reply : nil
        } }
        let before = gets().count
        for _ in 0..<2 { try await other.syncing() }
        #expect(try isBusy || other.fileText(files[2]) == "file 2")
        #expect(gets().count - before <= 5)
    }

    // MARK: - A copy that doesn't open

    /// Once the user has said so, this device's copy takes its place.
    @Test(arguments: [false, true])
    func thisDevicesCopyTakesThePlaceOfABadOne(isPulledAgain: Bool) async throws {
        let device = try SealedDevice()
        let id = try device.note("mine")
        let search = try device.search("mine too")
        try await device.synced()
        for (kind, id) in [("note", id), ("search", search)] {
            var bad = try #require(device.server.held(kind, id, in: device.account))
            (bad.rev, bad.data) = (try device.items.keys.revisionId(kind == "note" ? .note : .search, id: id, token: "bad"), WireItem.bytes(100))
            device.server.plant(bad, in: device.account)
        }
        let bad = try await device.synced().unverified
        #expect(Set(bad.map(\.id)) == [id, search])
        #expect(try await device.pushed { try await device.synced() }.isEmpty)

        for item in bad { #expect(try device.sync.replaceWithOwn(item, key: key)) }
        #expect(try device.stored(id)?.needsSync == true)
        if isPulledAgain { try device.write(SyncRepository.beginFullPull) }
        // An answer that is lost changes nothing about that
        device.server.change { $0.before = { $0.name == "v2/sync/push" ? .failure(.networkConnectionLost) : nil } }
        try await device.syncing()
        device.server.change { $0.before = { _ in nil } }
        #expect(try await device.synced().unverified.isEmpty)
        #expect(try device.textOnServer(id) == "mine" && device.stored(id)?.needsSync == false)
        guard case .search(let theirs) = try device.onServer("search", search) else { Issue.record("no search"); return }
        #expect(theirs.name == "mine too")

        // From then on it's an item like any other
        let other = try device.another()
        try await other.synced()
        try other.edit(id, "theirs")
        try await other.synced()
        try await device.synced()
        #expect(try device.text(id) == "theirs")
    }

    @Test func whatCannotTakeItsPlaceDoesNot() async throws {
        let device = try SealedDevice()
        let id = try device.note("mine")
        let unknown = UnverifiedItem(kind: "note", id: UUID().uuidString.lowercased(), rev: "bad", reason: "sealed")
        #expect(try !device.sync.replaceWithOwn(unknown, key: key))
        #expect(try !device.sync.replaceWithOwn(UnverifiedItem(kind: "version", id: id, rev: "bad", reason: "sealed"), key: key))
        #expect(try !device.sync.replaceWithOwn(UnverifiedItem(kind: "note", id: id, rev: "", reason: "noHead"), key: key))
        try ConflictRepository(db: device.db).save(ChangeVault.conflict(id: id, content: "theirs"), key: key)
        #expect(try !device.sync.replaceWithOwn(UnverifiedItem(kind: "note", id: id, rev: "bad", reason: "sealed"), key: key))
    }

    // MARK: - Held notes

    /// Only the user or the 30 days end that.
    @Test func aLaterDeletionDoesNotDeleteAHeldNote() async throws {
        let device = try SealedDevice()
        let id = try device.note("mine")
        try await device.synced()
        let chain = try #require(try device.stored(id)?.contentHash)
        for token in [SyncKeys.newToken(), SyncKeys.newToken()] {
            try device.plantDeletion(id, chain: [token, chain])
            try await device.synced()
            let held = try #require(try device.stored(id))
            #expect(try device.text(id) == "bin: mine" && held.deletedElsewhere && !held.needsSync && held.contentHash == token)
        }
    }
}
