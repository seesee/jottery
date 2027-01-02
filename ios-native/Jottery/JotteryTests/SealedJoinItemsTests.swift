import Foundation
import GRDB
import os
import Testing

@testable import Jottery

/// What becomes of each thing that version 1 left on a device, beside each thing that the account may have.
@Suite(.lettingGo)
struct SealedJoinItemsTests {
    private static let id = "11111111-1111-4111-8111-111111111111"
    private static let (zero, one, two) = (SealedDevice.hash("zero"), SealedDevice.hash("one"), SealedDevice.hash("two"))

    // MARK: - Every pair (SealedJoinOutcomes.swift)

    enum Here: String, CaseIterable, Sendable {
        case nothing, sent, sentWithoutAHash, edited, editedButForItsHash, pinned, new, newAndBinned
        case binned, binnedAndSent, editedAndBinned, goneElsewhere, goneElsewhereAndEdited
        case waiting, waitingAndUnreadable, deleted, deletedBeforeTheirs, deletedByAWrongClock

        func make(_ device: SealedDevice) throws {
            func note(text: String = "base", _ change: (inout NoteRecord) throws -> Void = { _ in }) throws {
                try device.old(text, id: id, change)
            }
            func deletion(_ time: String) throws {
                try device.write { try SyncRepository.recordDeletion(id: id, deletedAt: time, in: $0) }
            }
            switch self {
            case .nothing: break
            case .sent: try note()
            case .sentWithoutAHash: try note { ($0.contentHash, $0.parentHash, $0.hashChain, $0.syncHash) = (nil, nil, nil, nil) }
            case .edited: try note(SealedDevice.types("mine"))
            case .editedButForItsHash: try note(SealedDevice.types("mine", hash: nil))
            case .pinned: try note { ($0.pinned, $0.needsSync) = (true, true) }
            case .new: try note(text: "mine") { ($0.syncHash, $0.syncedAt, $0.needsSync) = (nil, nil, true) }
            case .newAndBinned:
                try note(text: "mine") {
                    try SealedDevice.bins()(&$0)
                    ($0.syncHash, $0.syncedAt, $0.needsSync) = (nil, nil, true)
                }
            case .binned:
                try note {
                    try SealedDevice.bins()(&$0)
                    $0.needsSync = true
                }
            case .binnedAndSent: try note(SealedDevice.bins())
            case .editedAndBinned:
                try note {
                    try SealedDevice.types("mine")(&$0)
                    try SealedDevice.bins()(&$0)
                }
            case .goneElsewhere:
                try note {
                    try SealedDevice.bins()(&$0)
                    $0.deletedElsewhere = true
                }
            case .goneElsewhereAndEdited:
                try note {
                    try SealedDevice.types("mine")(&$0)
                    $0.deletedElsewhere = true
                }
            case .waiting:
                try note(SealedDevice.types("mine"))
                try device.oldConflict(id, with: "asked about")
            case .waitingAndUnreadable:
                try note(SealedDevice.types("mine"))
                try device.oldConflict(id, with: "asked about")
                try device.write { try $0.execute(sql: "UPDATE note_sync_metadata SET conflict_data = 'damaged'") }
            case .deleted: try deletion("2026-05-20T10:00:00.000Z")
            // Between the two dates of theirs
            case .deletedBeforeTheirs: try deletion("2026-05-01T20:00:00.000Z")
            case .deletedByAWrongClock: try deletion("2026-06-03T10:00:00.000Z")
            }
        }

        private var id: String { SealedJoinItemsTests.id }
    }

    enum There: String, CaseIterable, Sendable {
        case nothing, same, older, newer, newerThanMine, another, withoutAHash, binned, gone, goneBefore, unreadable

        func make(_ device: SealedDevice) throws {
            func plant(_ text: String, _ chain: [String], _ change: (inout NoteRecord) throws -> Void = { _ in }) throws {
                try device.plant(SealedJoinItemsTests.id, text, chain: chain.map(SealedDevice.hash), change)
            }
            let id = SealedJoinItemsTests.id
            switch self {
            case .nothing: break
            case .same: try plant("base", ["one", "zero"])
            case .older: try plant("before", ["zero"])
            case .newer: try plant("theirs", ["three", "one", "zero"])
            case .newerThanMine: try plant("theirs", ["three", "two", "one", "zero"])
            case .another: try plant("theirs", ["other"])
            case .withoutAHash:
                let token = try device.items.keys.legacyToken(kind: "note", id: id, stored: "2026-05-02T10:00:00.000Z")
                try plant("base", [token])
                try device.plant(id, "base", chain: [token])
            case .binned: try plant("theirs", ["three", "one", "zero"], SealedDevice.bins(at: "2026-05-04T10:00:00.000Z"))
            case .gone: try device.plantDeletion(id, chain: ["three", "one", "zero"].map(SealedDevice.hash))
            // As a move makes it of version 1's, which has no chain
            case .goneBefore:
                try device.plantDeletion(id, chain: [
                    device.items.keys.legacyToken(kind: "note", id: id, stored: "2026-05-03T10:00:00.000Z"),
                ])
            case .unreadable: device.server.plant(WireItem(id: id), in: device.account)
            }
        }
    }

    /// What is on the device and on the server in the end, in one line.
    private func describe(_ device: SealedDevice) throws -> String {
        let id = Self.id
        var parts: [String] = []
        if let text = try device.text(id) {
            parts.append(text + (try device.stored(id)?.pinned == true ? " (pinned)" : ""))
        } else {
            parts.append(try device.deletion(id) == nil ? "-" : "deleted")
        }
        parts.append(device.server.held("note", id, in: device.account) == nil ? "-" : (try? device.textOnServer(id)) ?? "unreadable")
        if let conflict = try device.conflict(id) {
            parts.append("asks about " + (conflict.serverDeletedForGoodAt == nil ? conflict.serverContent : "a deletion"))
        }
        let history = try Set(device.historyTexts(id)).subtracting([try device.stored(id).map { try ChangeVault.opened($0.content) } ?? ""])
        if !history.isEmpty { parts.append("history: " + history.sorted().joined(separator: ", ")) }
        return parts.joined(separator: " | ")
    }

    @Test(arguments: Here.allCases) func whatIsHereMeetsWhatTheAccountHas(_ here: Here) async throws {
        for there in There.allCases {
            let device = try SealedDevice.before()
            try here.make(device)
            try there.make(device)
            let outcome = try await device.joins()
            #expect(try describe(device) == sealedJoinOutcomes["\(here) + \(there)"], "\(there)")
            #expect(outcome.lostByServer.isEmpty)

            // Nothing more comes of it
            let before = try device.everything(but: ["sealed_sync"])
            let requests = try await device.requests { try await device.synced() }
            // What the server has can be put right by another device, so an unsent change is offered again
            if there != .unreadable { #expect(requests == ["v2/vault", "v2/sync/pull"], "\(there)") }
            #expect(try device.everything(but: ["sealed_sync"]) == before, "\(there)")
        }
    }

    /// Under version 1 somebody deleted it for good, so it's in the bin here, and then it came back. Nobody sends that
    /// deletion again, so this bin would be the one to delete the note for everybody. `isBinnedHere`: the person put it
    /// there, since.
    @Test("A note that came back to the account isn't deleted for everybody by the bin of a device that joins", arguments: [false, true])
    func theBinOfAJoiningDeviceDeletesNothingThatIsBack(isBinnedHere: Bool) async throws {
        let device = try SealedDevice.before()
        try device.old("base", id: Self.id) {
            try SealedDevice.bins()(&$0)
            ($0.deletedElsewhere, $0.needsSync, $0.onlyBinned) = (true, isBinnedHere, isBinnedHere)
        }
        try There.older.make(device)
        try await device.joins()
        #expect(try device.text(Self.id) == (isBinnedHere ? "bin: base" : "before"))
        if !isBinnedHere { #expect(try device.history(Self.id).contains { try ChangeVault.opened($0.content) == "base" }) }
        _ = try device.notes.purgeOldDeletedNotes(olderThan: 0, key: SealedDevice.key)
        try await device.synced()
        #expect((device.server.held("note", Self.id, in: device.account)?.gone == true) == isBinnedHere)
    }

    // MARK: - Searches

    /// A search is never asked about: the later change wins, and an edit over a deletion.
    @Test(arguments: [
        ("sent", "nothing", "mine | mine"), ("sent", "same", "mine | mine"), ("sent", "another", "theirs | theirs"),
        ("sent", "gone", "- | deleted"), ("sent", "unreadable", "mine | unreadable"),
        ("edited", "nothing", "mine | mine"), ("edited", "same", "mine | mine"), ("edited", "another", "mine | mine"),
        ("edited", "gone", "mine | mine"), ("edited", "unreadable", "mine | unreadable"),
        ("edited before", "another", "theirs | theirs"),
    ]) func aSearchFromBeforeMeetsTheAccounts(_ here: String, _ there: String, _ ending: String) async throws {
        let device = try SealedDevice.before()
        let id = try device.search("mine")
        let time = here == "edited" ? "2026-05-10T10:00:00.000Z" : "2026-05-01T10:00:00.000Z"
        try device.write {
            try $0.execute(
                sql: "UPDATE saved_searches SET modified_at = ?, needs_sync = ?, synced_at = '2026-05-01T10:00:00.000Z' WHERE id = ?",
                arguments: [time, here != "sent", id]
            )
        }
        var theirs = try #require(try device.storedSearch(id))
        switch there {
        case "same", "another":
            let old = "2026-05-01T10:00:00.000Z"
            theirs.modifiedAt = there == "same" ? old : "2026-05-05T10:00:00.000Z"
            theirs.contentHash = there == "another" ? Self.one : try device.items.keys.legacyToken(kind: "search", id: id, stored: old)
            theirs.hashChain = try NoteRecord.encoded([try #require(theirs.contentHash)])
            if there == "another" { theirs.name = try ChangeVault.sealed("theirs") }
            device.server.plant(WireItem(try device.items.outgoing(theirs).item), in: device.account)
        case "gone": try device.plantDeletion(id, kind: "search", chain: [Self.zero])
        case "unreadable": device.server.plant(WireItem(kind: "search", id: id), in: device.account)
        default: break
        }
        try await device.joins()
        func server() throws -> String {
            guard device.server.held("search", id, in: device.account) != nil else { return "-" }
            switch try? device.onServer("search", id) {
            case .search(let body): return body.name
            case .deletion: return "deleted"
            default: return "unreadable"
            }
        }
        #expect(try "\(device.searchName(id) ?? "-") | \(server())" == ending)
    }

    // MARK: - What only goes up because the account lacks it

    enum Meanwhile: CaseIterable, Sendable { case nothing, closed, edited, binned }

    /// Another device's deletion arrives before the upload. It wins over what nobody here has touched, and over
    /// nobody's words.
    @Test(arguments: Meanwhile.allCases, [NoteRecord.kind, "search"])
    func aDeletionBeforeTheUploadWinsOnlyOverWhatNobodyTouched(_ meanwhile: Meanwhile, kind: String) async throws {
        let device = try SealedDevice.before()
        let isNote = kind == NoteRecord.kind
        let id = isNote ? try device.old("mine") : try device.search("mine")
        if !isNote { try device.write { try $0.execute(sql: "UPDATE saved_searches SET needs_sync = 0, synced_at = modified_at") } }
        device.server.change { $0.before = { $0.name == "v2/sync/push" ? .status(500) : nil } }
        guard case .joined(let outcome, _) = await device.service.join(password: SealedDevice.password) else {
            Issue.record("only the upload failed")
            return
        }
        #expect(outcome.stop == .serverFault)
        device.server.change { $0.before = { _ in nil } }
        try device.plantDeletion(id, kind: kind, chain: [SealedDevice.hash("gone")])
        switch meanwhile {
        case .nothing, .closed: break
        case .edited: if isNote { try device.edit(id, "typed") } else { try rename(id, "typed", on: device) }
        case .binned: if isNote { try device.notes.softDelete(id: id, key: SealedDevice.key) } else { return }
        }
        let now = meanwhile == .closed ? device.reopened() : device
        try await now.synced()
        try await now.synced()
        let text = isNote ? try now.text(id) : try now.searchName(id)
        #expect(text == (meanwhile == .edited ? "typed" : isNote ? "bin: mine" : nil))
        #expect(device.server.held(kind, id, in: device.account)?.gone == (meanwhile != .edited))
    }

    private func rename(_ id: String, _ name: String, on device: SealedDevice) throws {
        try device.searches.update(id: id, name: name, query: "#q", key: SealedDevice.key)
    }

    // MARK: - The same state

    /// Two devices could differ in it for ever: a date has no token of its own.
    @Test func theAccountsDatesAreTaken() async throws {
        let device = try SealedDevice.before()
        try device.old("the same", id: Self.id) { $0.modifiedAt = "2026-05-02T10:00:07.000Z" }
        try device.plant(Self.id, "the same", chain: [Self.one, Self.zero])
        let search = try device.search("the same")
        try device.write {
            try $0.execute(
                sql: "UPDATE saved_searches SET needs_sync = 0, synced_at = modified_at, content_hash = ?, hash_chain = ?",
                arguments: [Self.one, NoteRecord.encoded([Self.one])]
            )
        }
        var theirs = try #require(try device.storedSearch(search))
        theirs.modifiedAt = "2026-05-02T10:00:00.000Z"
        device.server.plant(WireItem(try device.items.outgoing(theirs).item), in: device.account)
        try await device.joins()
        #expect(try device.stored(Self.id)?.modifiedAt == "2026-05-02T10:00:00.000Z")
        #expect(try device.storedSearch(search)?.modifiedAt == "2026-05-02T10:00:00.000Z")
    }

    /// Version 1 leaves devices with one hash and different chains, and the next edit on each would carry that on.
    /// `when`: what brings the account's state, a joining or any sync after it.
    @Test(arguments: ["joining", "later", "an unsent edit"]) func theAccountsChainIsTaken(_ when: String) async throws {
        let device = try SealedDevice.before()
        try device.old("the same", id: Self.id)
        let search = try device.search("the same")
        try device.write {
            try $0.execute(
                sql: "UPDATE saved_searches SET needs_sync = 0, synced_at = modified_at, content_hash = ?, hash_chain = ?",
                arguments: [Self.one, NoteRecord.encoded([Self.one, Self.zero])]
            )
        }
        let chain = [Self.one, SealedDevice.hash("between"), Self.zero]
        var theirs = try #require(try device.storedSearch(search))
        func plant(_ chain: [String]) throws {
            try device.plant(Self.id, "the same", chain: chain)
            theirs.hashChain = try NoteRecord.encoded(chain)
            device.server.plant(WireItem(try device.items.outgoing(theirs).item), in: device.account)
        }
        try plant(when == "joining" ? chain : [Self.one, Self.zero])
        try await device.joins()
        if when != "joining" {
            if when == "an unsent edit" { try device.edit(Self.id, "typed") }
            try plant(chain)
            // Brought before anything goes up
            device.server.change { $0.before = { $0.name == "v2/sync/push" ? .status(500) : nil } }
            _ = try await device.syncing()
        }
        func stored(_ text: String?) throws -> [String] { try JSONDecoder().decode([String].self, from: Data(try #require(text).utf8)) }
        let held = try stored(device.stored(Self.id)?.hashChain)
        // An edit that is built on the other chain already keeps its own
        #expect(when == "an unsent edit" ? Array(held.dropFirst()) == [Self.one, Self.zero] : held == chain)
        #expect(try stored(device.storedSearch(search)?.hashChain) == chain)
        #expect(try device.history(Self.id).allSatisfy { $0.reason != "pre-overwrite" })
    }

    /// The same text with another chain and another date, while the note is open in the editor: nothing to ask about.
    @Test(arguments: [false, true], [false, true])
    func anOpenNoteTakesThemWithoutAQuestion(whileJoining: Bool, isTypedIn: Bool) async throws {
        let device = try SealedDevice.before()
        try device.old("the same", id: Self.id)
        try device.plant(Self.id, "the same", chain: [Self.one, Self.zero])
        if !whileJoining { try await device.joins() }
        let chain = [Self.one, SealedDevice.hash("between"), Self.zero]
        try device.plant(Self.id, "the same", chain: chain) { $0.modifiedAt = "2026-05-02T10:00:09.000Z" }
        let isOver = OSAllocatedUnfairLock(initialState: !isTypedIn)
        device.around.state.withLock {
            $0.typing = { if !isOver.withLock({ let was = $0; $0 = true; return was }) { try? device.edit(Self.id, "typed") } }
        }
        try device.write { if !whileJoining { try SyncRepository.beginFullPull(in: $0) } }
        let outcome = whileJoining ? try await device.joins() : try await device.synced()
        #expect(try outcome.conflictNoteIds.isEmpty && device.conflict(Self.id) == nil)
        // What was typed after the push goes with the next one
        if isTypedIn { #expect(try await device.synced().conflictNoteIds.isEmpty) }
        #expect(try device.text(Self.id) == (isTypedIn ? "typed" : "the same"))
        #expect(try device.textOnServer(Self.id) == (isTypedIn ? "typed" : "the same"))
        if !isTypedIn { #expect(try device.stored(Self.id)?.hashChain == NoteRecord.encoded(chain)) }
        #expect(try device.stored(Self.id)?.needsSync == false && device.history(Self.id).allSatisfy { $0.reason != "pre-overwrite" })
    }

    // MARK: - A deletion that doesn't say of what

    enum Since: String, CaseIterable, Sendable { case nothing, backAndBinned, backSentAndBinned, deleted }

    /// One that version 1 made, and that was moved: it names no state of the note. Once it's known here, it's no news,
    /// and no sign that the server has lost something.
    @Test(arguments: Since.allCases) func anOldDeletionIsNoLossWhateverIsDoneSince(_ since: Since) async throws {
        let device = try SealedDevice.before()
        try device.old("text", id: Self.id)
        try There.goneBefore.make(device)
        #expect(try await device.joins().lostByServer.isEmpty)
        #expect(try device.stored(Self.id)?.deletedElsewhere == true)
        if since == .backAndBinned || since == .backSentAndBinned {
            try device.notes.restore(id: Self.id, key: SealedDevice.key)
            if since == .backSentAndBinned { try await device.synced() }
            try device.notes.softDelete(id: Self.id, key: SealedDevice.key)
        } else if since == .deleted {
            try device.notes.permanentlyDelete(id: Self.id, key: SealedDevice.key)
        }
        for _ in 1...2 {
            try device.write(SyncRepository.beginFullPull)
            #expect(try await device.synced().lostByServer.isEmpty)
        }
        #expect(try device.stored(Self.id).map { try ChangeVault.opened($0.content) } == (since == .deleted ? nil : "text"))
    }

    /// It waits for the user, beside a note with something to choose, who then puts the note in the bin.
    @Test(arguments: [false, true]) func anOldDeletionInAConflictIsNoLossEither(isSettled: Bool) async throws {
        let device = try SealedDevice.before()
        try device.old("base", id: Self.id, SealedDevice.types("mine"))
        try There.another.make(device)
        try await device.joins()
        #expect(try device.conflict(Self.id)?.serverContent == "theirs")
        try There.goneBefore.make(device)
        #expect(try await device.synced().lostByServer.isEmpty)
        #expect(try device.conflict(Self.id)?.serverDeletedForGoodAt != nil)
        if isSettled { #expect(try await device.service.resolveConflict(noteId: Self.id, strategy: .keepLocal)) }
        try device.notes.softDelete(id: Self.id, key: SealedDevice.key)
        for _ in 1...2 {
            try device.write(SyncRepository.beginFullPull)
            #expect(try await device.synced().lostByServer.isEmpty)
        }
        #expect(try device.stored(Self.id).map { try ChangeVault.opened($0.content) } == "mine")
    }

    // MARK: - History and files

    @Test func whatTheAccountLacksOfANoteGoesUpToo() async throws {
        let device = try SealedDevice.before()
        let (here, both, nowhere) = (try device.file("only here"), try device.file("in both"), try device.file("nowhere"))
        try device.write { try $0.execute(sql: "DELETE FROM attachments WHERE id = ?", arguments: [nowhere.data]) }
        func refs(_ files: [AttachmentRef]) throws -> String { try SealedDevice.named(files) }
        try device.old("now", id: Self.id) { $0.attachments = try refs([here, both, nowhere]) }
        for (version, text) in [(1, "first"), (2, "second")] {
            var old = NoteVersionRecord.from(try device.record(Self.id, text, chain: [Self.zero]), reason: "sync")
            (old.versionKey, old.version, old.contentHash) = ("\(Self.id):\(version)", version, SealedDevice.hash(text))
            try device.write { try old.insert($0) }
            if version == 1 { device.server.plant(WireItem(try device.items.outgoing(old).item), in: device.account) }
        }
        try device.plant(Self.id, "now", chain: [Self.one, Self.zero]) { $0.attachments = try refs([here, both, nowhere]) }
        device.server.vault(of: device.account) { $0.blobs[both.id] = Data(count: 40) }
        let other = try device.old("another one", chain: ["three"])

        let outcome = try await device.joins()
        let vault = device.server.vault(of: device.account)
        #expect(vault.items.keys.filter { $0.hasPrefix("version \(Self.id)") }.count == 2)
        #expect(Set(vault.blobs.keys) == [here.id, both.id])
        #expect(try device.textOnServer(other) == "another one")
        #expect(outcome.lackingFiles == [Self.id: [nowhere.id]])
        // What is here isn't asked for
        let asked = device.server.requests.filter { $0.method == "GET" && $0.name == "v2/blobs" }.map { $0.route.last }
        #expect(Set(asked) == [nowhere.id])
        #expect(try device.fileText(here) == "only here" && device.fileText(both) == "in both")
    }

    /// The server drops the versions of a note with it, so those that it's known to have go up with the note too.
    @Test func theHistoryOfWhatTheAccountLacksGoesUpAgain() async throws {
        let device = try SealedDevice.before()
        try device.old("now", id: Self.id)
        var old = NoteVersionRecord.from(try device.record(Self.id, "first", chain: [Self.zero]), reason: "sync")
        (old.versionKey, old.version) = ("\(Self.id):1", 1)
        try device.write { try old.insert($0) }
        device.server.plant(WireItem(try device.items.outgoing(old).item), in: device.account)
        let pushed = try await device.pushed { try await device.joins() }
        #expect(pushed.contains("note \(Self.id)") && pushed.contains { $0.hasPrefix("version \(Self.id)") })
    }

    /// Whatever the account has, and however late the deletion is.
    @Test(arguments: [false, true]) func aDeletionOfWhatIsHereAgainIsDropped(isThere: Bool) async throws {
        let device = try SealedDevice.before()
        try device.old("base", id: Self.id)
        let search = try device.search("search")
        for (kind, id) in [("note", Self.id), ("search", search)] {
            try device.write { try DeletionRecord(kind: kind, id: id, deletedAt: "2026-05-20T10:00:00.000Z").insert($0) }
        }
        if isThere { try device.plant(Self.id, "base", chain: [Self.one, Self.zero]) }
        try await device.joins()
        #expect(try device.deletion(Self.id) == nil && device.deletion(search, kind: "search") == nil)
        #expect(try device.text(Self.id) == "base" && device.textOnServer(Self.id) == "base")
        #expect(try device.searchName(search) == "search" && device.server.held("search", search, in: device.account)?.gone == false)
    }

    /// Another device deleted it, and it was taken out of the bin since.
    @Test func whatIsOutOfTheBinAgainGoesUp() async throws {
        let device = try SealedDevice.before()
        try device.old("back", id: Self.id) { $0.deletedElsewhere = true }
        try await device.joins()
        #expect(try device.textOnServer(Self.id) == "back" && device.stored(Self.id)?.deletedElsewhere == false)
    }

    /// What the server of before had is known under the new token too.
    @Test func whatIsUnsentKeepsWhatTheServerHad() async throws {
        let device = try SealedDevice.before()
        try device.old("base", id: Self.id, SealedDevice.types("mine"))
        device.server.change { $0.before = { $0.name == "v2/sync/pull" ? .status(500) : nil } }
        _ = await device.service.join(password: SealedDevice.password)
        let note = try #require(try device.stored(Self.id))
        #expect(try device.isComparing() && note.needsSync && note.syncHash == Self.one)
        #expect(note.contentHash != Self.two && note.contentHash != Self.one)
    }

    /// The pull brings a note, and then something of the same name that nobody can open. The conflict that the first
    /// made is with this account, so it isn't one from before.
    @Test func aConflictOfTheSamePullStays() async throws {
        let device = try SealedDevice.before()
        try device.old("base", id: Self.id, SealedDevice.types("mine"))
        try device.plant(Self.id, "theirs", chain: [SealedDevice.hash("other")])
        try device.plant(UUID().uuidString.lowercased(), "another one", chain: [SyncKeys.newToken()])
        let isOver = OSAllocatedUnfairLock(initialState: false)
        device.server.change {
            $0.pageLimit = 1
            $0.after = { request, _ in
                guard request.name == "v2/sync/pull", !isOver.withLock({ let was = $0; $0 = true; return was }) else { return nil }
                device.server.plant(WireItem(id: Self.id), in: device.account)
                return nil
            }
        }
        _ = await device.service.join(password: SealedDevice.password)
        #expect(try !device.isComparing() && device.conflict(Self.id)?.serverContent == "theirs")
        #expect(try device.text(Self.id) == "mine")
    }

    // MARK: - Damaged

    /// None of it stops the rest, and nothing of it is dropped.
    @Test func aDamagedRowStopsNothing() async throws {
        let device = try SealedDevice.before()
        let healthy = try device.old("healthy", chain: ["healthy"])
        let chain = try device.old("its chain", chain: ["chain"]) {
            try SealedDevice.types("its chain is no list")(&$0)
            $0.hashChain = "no list"
        }
        let hash = try device.old("its hash") { ($0.contentHash, $0.parentHash, $0.hashChain) = ("no hash!", "nor this", #"["no hash!"]"#) }
        let files = try device.old("its files", chain: ["files"]) {
            $0.attachments = #"[{"id":"x"}]"#
            $0.needsSync = true
        }
        let date = try device.old("its date") { ($0.contentHash, $0.hashChain, $0.modifiedAt) = (nil, nil, "yester\nday") }
        var version = NoteVersionRecord.from(try #require(try device.stored(healthy)), reason: "sync")
        (version.versionKey, version.contentHash, version.parentHash) = ("\(healthy):1", "no hash!", "nor this")
        try device.write { [version] in try version.insert($0) }

        let outcome = try await device.joins()
        for id in [healthy, chain, hash] { #expect(try device.textOnServer(id) == device.text(id)) }
        #expect(try device.onServer("version", "\(healthy):1") != nil)
        // Held back, and named as such
        for id in [files, date] {
            #expect(device.server.held("note", id, in: device.account) == nil)
            #expect(try device.stored(id)?.needsSync == true)
        }
        #expect(Set(outcome.heldBack.map(\.id)).isSuperset(of: [files, date]))
        #expect(try await Set(device.synced().heldBack.map(\.id)).isSuperset(of: [files, date]))
    }

    /// The account has something of it, so what is here doesn't go up as if it hadn't.
    @Test func whatCannotBeOpenedIsNotTakenForLacking() async throws {
        let device = try SealedDevice.before()
        try device.old("mine", id: Self.id)
        let search = try device.search("mine")
        try device.write { try $0.execute(sql: "UPDATE saved_searches SET needs_sync = 0, synced_at = modified_at") }
        device.server.plant(WireItem(id: Self.id), in: device.account)
        device.server.plant(WireItem(kind: "search", id: search), in: device.account)

        #expect(try await device.pushed { try await device.joins() } == [])
        #expect(try device.stored(Self.id)?.needsSync == false && device.storedSearch(search)?.needsSync == false)
        #expect(try device.text(Self.id) == "mine" && device.searchName(search) == "mine")
    }

    /// An account's copy that nobody can open isn't gone over before it's known what is here.
    @Test func nothingIsRepairedWhileJoining() async throws {
        let device = try SealedDevice.before()
        try device.old("mine", id: Self.id)
        device.server.plant(WireItem(id: Self.id), in: device.account)
        device.server.plant(WireItem(), in: device.account)
        // One item to a page, so that this one is known before the pull is over
        device.server.change { $0.pageLimit = 1 }
        let tries = OSAllocatedUnfairLock(initialState: 0)
        device.around.state.withLock { around in
            around.passes = { moment in
                guard moment == .afterStoring, try device.sync.isComparing(),
                      let item = try device.sync.unverifiedItems().first(where: { $0.id == Self.id }) else { return }
                tries.withLock { $0 += 1 }
                #expect(try !device.sync.replaceWithOwn(item, key: SealedDevice.key))
            }
        }
        try await device.joins()
        #expect(tries.withLock { $0 } > 0)
        let item = try #require(try device.sync.unverifiedItems().first { $0.id == Self.id })
        #expect(try device.sync.replaceWithOwn(item, key: SealedDevice.key))
        try await device.synced()
        #expect(try device.textOnServer(Self.id) == "mine")
    }

    // MARK: - Two sides under one token

    /// Version 1 gave a note no new hash for the bin, and the app once none for a file.
    enum Differs: CaseIterable, Sendable { case bin, file }

    /// What becomes of the conflict once this device is in the account.
    enum Next: CaseIterable, Sendable { case again, edited, editedBefore, goesOn, wentOnBefore, nextKey, isOurs }

    /// This device's side of a conflict from version 1, and the server's under the same token.
    private func oneToken(_ differs: Differs, chain: [String], wentOn: Bool = false, editedBefore: Bool = false) async throws -> (SealedDevice, AttachmentRef, AttachmentRef) {
        let device = try SealedDevice.before()
        let (mine, theirs) = (try device.file("mine"), try device.file("theirs"))
        try device.old("base", id: Self.id, chain: chain) {
            $0.needsSync = true
            if differs == .bin { try SealedDevice.bins()(&$0) } else { $0.attachments = try SealedDevice.named([mine]) }
            if editedBefore { try SealedDevice.types("mine")(&$0) }
        }
        let files = differs == .file ? [theirs] : []
        try device.oldConflict(Self.id, with: "base", hash: chain[0], files: files)
        try device.plant(Self.id, wentOn ? "theirs" : "base", chain: ((wentOn ? ["three"] : []) + chain).map(SealedDevice.hash)) {
            $0.attachments = try SealedDevice.named(files)
        }
        try await device.joins()
        return (device, mine, theirs)
    }

    @Test("A note comes out of the bin, or a file is gone, as a conflict ends that nobody was asked about", arguments: Differs.allCases, Next.allCases)
    func twoSidesUnderOneToken(_ differs: Differs, _ next: Next) async throws {
        for chain in [["one", "zero"], ["one"]] {
            let (device, mine, theirs) = try await oneToken(differs, chain: chain, wentOn: next == .wentOnBefore, editedBefore: next == .editedBefore)
            func files(_ refs: [AttachmentRef]?) -> [String] { (refs ?? []).map(\.id) }
            func planted(_ text: String, _ tokens: [String], on other: SealedDevice) throws {
                try other.plant(Self.id, text, chain: tokens) {
                    if differs == .file { $0.attachments = try SealedDevice.named([theirs]) }
                }
            }
            let hashes = chain.map(SealedDevice.hash)
            switch next {
            case .again, .editedBefore, .wentOnBefore: break
            case .edited: try device.edit(Self.id, "mine")
            case .goesOn: try planted("theirs", [SealedDevice.hash("three")] + hashes, on: device)
            case .nextKey:
                try device.accountMoves()
                var moved = try device.record(Self.id, "base", chain: hashes)
                if differs == .file { moved.attachments = try SealedDevice.named([theirs]) }
                device.server.plant(try SealedDevice.sealed(moved, with: SyncKeys(syncKey: ChangeVault.otherSyncKey)), in: device.account)
                try await device.joins()
            case .isOurs:
                // As if its answer had been lost
                let ours = try #require(try device.stored(Self.id))
                device.server.plant(WireItem(try device.items.outgoing(ours).item), in: device.account)
            }
            for _ in 1...2 {
                try device.write(SyncRepository.beginFullPull)
                try await device.synced()
            }

            let (note, conflict) = (try #require(try device.stored(Self.id)), try device.conflict(Self.id))
            #expect(note.deleted == (differs == .bin), "\(chain)")
            #expect(files(SyncService.decodeAttachments(note.attachments)) == (differs == .file ? [mine.id] : []), "\(chain)")
            #expect(try device.text(Self.id)?.hasSuffix([.edited, .editedBefore].contains(next) ? "mine" : "base") == true, "\(chain)")
            if next == .isOurs {
                #expect(conflict == nil && !note.needsSync, "\(chain)")
                let history = try device.history(Self.id).flatMap { files(SyncService.decodeAttachments($0.attachments)) }
                #expect(differs == .bin || history.contains(theirs.id), "\(chain)")
                continue
            }
            #expect(conflict?.serverContent == ([.goesOn, .wentOnBefore].contains(next) ? "theirs" : "base"), "\(chain)")
            #expect(conflict?.serverDeleted != true && files(conflict?.serverAttachments) == (differs == .file ? [theirs.id] : []), "\(chain)")
            #expect(note.contentHash != conflict?.serverContentHash, "\(chain)")

            // What is chosen arrives, whichever it is
            #expect(try await device.service.resolveConflict(noteId: Self.id, strategy: .keepLocal))
            try await device.synced()
            // Of another key than the one that it is made with
            guard next != .nextKey else {
                #expect(try device.stored(Self.id)?.needsSync == false && device.stored(Self.id)?.deleted == (differs == .bin), "\(chain)")
                continue
            }
            let other = try device.another()
            try await other.synced()
            #expect(try other.stored(Self.id)?.deleted == (differs == .bin) && other.text(Self.id) == device.text(Self.id), "\(chain)")
            #expect(files(SyncService.decodeAttachments(try other.stored(Self.id)?.attachments ?? "[]")) == (differs == .file ? [mine.id] : []), "\(chain)")
        }
    }

    /// What another device does while this one is disconnected.
    enum WhileAway: CaseIterable, Sendable { case nothing, goesOnFromMine, deletesIt }

    /// The other side can be nowhere else by then, and it's in no backup of this device either.
    @Test("This device's text, or the other one's, is gone without a question once it was disconnected during a conflict and connected again", arguments: [
        (true, false), (true, true), (false, false), (false, true),
    ], WhileAway.allCases)
    func disconnectedInAConflict(_ before: (isOneToken: Bool, wasIn: Bool), _ meanwhile: WhileAway) async throws {
        var device = try SealedDevice.before()
        let mine = [before.isOneToken ? "one" : "own", "zero"].map(SealedDevice.hash)
        try device.old("my text", id: Self.id, chain: [before.isOneToken ? "one" : "own", "zero"]) { $0.needsSync = true }
        let file = try device.file("theirs")
        try device.oldConflict(Self.id, with: "theirs", hash: "one", files: [file])
        try device.plant(Self.id, "theirs", chain: ["one", "zero"].map(SealedDevice.hash)) { $0.attachments = try SealedDevice.named([file]) }
        if before.wasIn { try await device.joins() }

        try device.sync.clearAccount()
        switch meanwhile {
        case .nothing: break
        case .goesOnFromMine: try device.plant(Self.id, "later", chain: [SealedDevice.hash("three")] + mine)
        case .deletesIt: try device.plantDeletion(Self.id, chain: [SealedDevice.hash("three")] + mine)
        }
        try device.sync.beginAccount(userId: device.account.userId)
        device = device.reopened()
        try await device.joins()
        for _ in 1...2 {
            try device.write(SyncRepository.beginFullPull)
            try await device.synced()
        }
        func hasTheirs() throws -> Bool {
            try device.history(Self.id).contains { try ChangeVault.opened($0.content) == "theirs" && SyncService.decodeAttachments($0.attachments).map(\.id) == [file.id] }
        }
        #expect(try device.text(Self.id) == "my text")
        let conflict = try device.conflict(Self.id)
        switch meanwhile {
        case .nothing: #expect(conflict?.serverContent == "theirs")
        case .goesOnFromMine: #expect(try conflict?.serverContent == "later" && hasTheirs())
        // As it joins, an unsent edit outlives a deletion without a question
        case .deletesIt: #expect(try (conflict?.serverDeletedForGoodAt != nil) == before.wasIn && hasTheirs())
        }
        // What is chosen arrives, and the other side is in the history
        if conflict != nil { #expect(try await device.service.resolveConflict(noteId: Self.id, strategy: .keepLocal)) }
        try await device.synced()
        let other = try device.another()
        try await other.synced()
        #expect(try other.text(Self.id) == "my text" && hasTheirs())
    }

    /// How the other side of the conflict differs from this one, whose token it has but in an ordinary conflict.
    enum Replaced: CaseIterable, Sendable { case bin, file, text, ordinary }
    /// When a third device that had this side's state has gone on from it, or sent the same as this one has, or has deleted
    /// the note and brought it back. Or the person has chosen the other side here before that, which is then what can get lost.
    enum Third: CaseIterable, Sendable {
        case asItJoins, onceIn, sameAsItJoins, sameOnceIn, afterDeletingIt, onceTheirsIsChosen, underTheNextKeyThen
    }

    /// Its token is in the chain of what the server has then, which says that somebody knew it. Under that token, they knew
    /// this side. A joining ends the old conflict and raises it again from what it pulls, and that must be known afterwards.
    @Test("A file or a text of the other side is nowhere any more, once a third device went on from this side", arguments: Replaced.allCases, Third.allCases)
    func theOtherSideIsReplaced(_ replaced: Replaced, _ third: Third) async throws {
        let device = try SealedDevice.before()
        let (mine, theirs) = (try device.file("mine"), try device.file("theirs"))
        let hasOwnText = replaced == .text || replaced == .ordinary
        let isSame = third == .sameAsItJoins || third == .sameOnceIn
        let isChosen = third == .onceTheirsIsChosen || third == .underTheNextKeyThen
        func asHere(_ note: inout NoteRecord) throws {
            if replaced == .bin { try SealedDevice.bins()(&note) }
            if replaced == .file { note.attachments = try SealedDevice.named([mine]) }
        }
        try device.old(hasOwnText ? "my text" : "base", id: Self.id, chain: [replaced == .ordinary ? "own" : "one", "zero"]) {
            $0.needsSync = true
            try asHere(&$0)
        }
        let files = replaced == .file ? [theirs] : []
        try device.oldConflict(Self.id, with: hasOwnText ? "their text" : "base", hash: "one", files: files)
        func goesOn(_ tokens: [String]) throws {
            var note = try device.record(Self.id, isSame ? hasOwnText ? "my text" : "base" : "went on", chain: tokens.map(SealedDevice.hash))
            if isSame || replaced == .file { try asHere(&note) }
            let item = third == .underTheNextKeyThen ? try SealedDevice.sealed(note, with: SyncKeys(syncKey: ChangeVault.otherSyncKey))
                : WireItem(try device.items.outgoing(note).item)
            device.server.plant(item, in: device.account)
        }
        if third != .asItJoins && third != .sameAsItJoins {
            try device.plant(Self.id, hasOwnText ? "their text" : "base", chain: ["one", "zero"].map(SealedDevice.hash)) {
                $0.attachments = try SealedDevice.named(files)
            }
            try await device.joins()
            #expect(try device.conflict(Self.id)?.serverContent == (hasOwnText ? "their text" : "base"))
            if third == .afterDeletingIt {
                try device.plantDeletion(Self.id, chain: ["gone", "one", "zero"].map(SealedDevice.hash))
                try await device.synced()
                #expect(try device.conflict(Self.id)?.serverDeletedForGoodAt != nil)
            }
            if isChosen {
                if replaced != .ordinary { try hasThisSideInItsHistory(device) }
                #expect(try await device.service.resolveConflict(noteId: Self.id, strategy: .keepServer))
            }
            if third == .underTheNextKeyThen { try device.accountMoves() }
            try goesOn(["two"] + (third == .afterDeletingIt ? ["gone"] : []) + ["one", "zero"])
            if third == .underTheNextKeyThen { try await device.joins() }
        } else {
            try goesOn(["two", "one", "zero"])
            try await device.joins()
        }
        try await device.synced()
        // And on, which keeps nothing twice
        if !isSame { try goesOn(["three", "two", "one", "zero"]) }
        try await device.synced()

        let conflict = try device.conflict(Self.id)
        if isChosen {
            // Kept as it was chosen or as it was replaced, and once
            #expect(try device.text(Self.id) == "went on" && conflict == nil)
            let kept = try device.history(Self.id).filter {
                hasOwnText ? try ChangeVault.opened($0.content) == "their text"
                    : SyncService.decodeAttachments($0.attachments).map(\.id) == files.map(\.id)
            }
            #expect(kept.count == 1)
            return
        }
        #expect(isSame ? conflict == nil : conflict?.serverContent == "went on")
        let kept = try device.history(Self.id).filter {
            hasOwnText ? try ChangeVault.opened($0.content) == "their text"
                : replaced == .bin || SyncService.decodeAttachments($0.attachments).map(\.id) == [theirs.id]
        }
        #expect(kept.count == (replaced == .file || replaced == .text ? 1 : 0))
        for version in kept {
            #expect(version.contentHash?.isEmpty == false && version.contentHash != SealedDevice.hash("one"))
            #expect(device.server.held("version", version.versionKey, in: device.account) != nil, "only here")
        }
    }

    /// As a sync of version 1 left it there, under the token that the other side has too.
    private func hasThisSideInItsHistory(_ device: SealedDevice) throws {
        try device.write { db in
            var version = NoteVersionRecord.from(try #require(try NoteRecord.fetchOne(db, key: Self.id)), reason: "sync")
            (version.versionKey, version.contentHash) = (CryptoService.generateUUID(), SealedDevice.hash("one"))
            try version.insert(db)
        }
    }

    @Test("Of two texts under one token, the one that wasn't chosen is nowhere", arguments: [ConflictResolutionStrategy.keepLocal, .keepServer, .keepBoth])
    func neitherTextGoes(_ choice: ConflictResolutionStrategy) async throws {
        let device = try SealedDevice.before()
        try device.old("my text", id: Self.id, chain: ["one", "zero"]) { $0.needsSync = true }
        try device.oldConflict(Self.id, with: "their text", hash: "one")
        try device.plant(Self.id, "their text", chain: ["one", "zero"].map(SealedDevice.hash))
        try await device.joins()
        try hasThisSideInItsHistory(device)
        #expect(try await device.service.resolveConflict(noteId: Self.id, strategy: choice))
        for _ in 1...2 {
            try device.write(SyncRepository.beginFullPull)
            try await device.synced()
        }
        #expect(try device.conflict(Self.id) == nil)
        let stored = try device.read { try String.fetchAll($0, sql: "SELECT content FROM notes UNION ALL SELECT content FROM note_versions") }
        #expect(Set(try stored.map(ChangeVault.opened)) == ["my text", "their text"])
    }

    /// Settled, this side is built on the other one. That holds whatever happens before it's sent.
    @Test("Somebody who has answered to keep theirs is asked again as the device joins", arguments: [true, false], Differs.allCases)
    func whatWasAnsweredStaysAnswered(isInAlready: Bool, _ differs: Differs) async throws {
        let (device, mine, theirs) = try await oneToken(differs, chain: ["one", "zero"])
        if isInAlready {
            #expect(try await device.service.resolveConflict(noteId: Self.id, strategy: .keepLocal))
        } else {
            // As version 1 settles one, on top of the server's
            try device.write { db in
                var note = try #require(try NoteRecord.fetchOne(db, key: Self.id))
                let chain = ["two", "one", "zero"].map(SealedDevice.hash)
                (note.contentHash, note.parentHash, note.hashChain) = (chain[0], chain[1], try NoteRecord.encoded(chain))
                (note.syncHash, note.needsSync) = (chain[1], true)
                try note.update(db)
                try ConflictRepository.remove(noteId: Self.id, in: db)
            }
        }
        // Closed before that goes up, and then the account has another key
        try device.accountMoves()
        var there = try device.record(Self.id, "base", chain: ["one", "zero"].map(SealedDevice.hash))
        if differs == .file { there.attachments = try SealedDevice.named([theirs]) }
        device.server.plant(try SealedDevice.sealed(there, with: SyncKeys(syncKey: ChangeVault.otherSyncKey)), in: device.account)
        let later = device.reopened()
        try await later.joins()
        try await later.synced()
        let note = try #require(try later.stored(Self.id))
        #expect(try later.conflict(Self.id) == nil && !note.needsSync && note.deleted == (differs == .bin))
        #expect(SyncService.decodeAttachments(note.attachments).map(\.id) == (differs == .file ? [mine.id] : []))
        #expect(note.contentHash != SealedDevice.hash("one"))
    }

    @Test("Somebody is asked to choose between two sides that are the same, or hears that the server lost one", arguments: [["one", "zero"], ["one"]])
    func theSameSideTwiceUnderOneToken(chain: [String]) async throws {
        let device = try SealedDevice.before()
        try device.old("base", id: Self.id, chain: chain) { $0.needsSync = true }
        try device.oldConflict(Self.id, with: "base", hash: chain[0])
        try device.plant(Self.id, "base", chain: chain.map(SealedDevice.hash))
        let outcome = try await device.joins()
        #expect(try outcome.lostByServer.isEmpty && device.conflict(Self.id) == nil && device.stored(Self.id)?.needsSync == false)
        #expect(try device.stored(Self.id)?.contentHash == SealedDevice.hash(chain[0]))
    }

    // MARK: - Another key

    /// As after another device's move, which gives everything the same tokens.
    @Test func aDeviceThatIsInJoinsTheNextKeyTheSameWay() async throws {
        let device = try SealedDevice.before()
        let (same, edited, lacking) = (try device.old("same"), try device.old("old"), try device.old("lacking"))
        try await device.joins()
        let moved = try [same, edited].map { id in
            try SealedDevice.sealed(try #require(try device.stored(id)), with: SyncKeys(syncKey: ChangeVault.otherSyncKey))
        }
        try device.edit(edited, "typed since")
        try device.accountMoves()
        for item in moved { device.server.plant(item, in: device.account) }
        #expect(try await device.syncing().stop == .needsKey)
        let pushed = try await device.pushed { try await device.joins() }
        #expect(Set(pushed.filter { $0.hasPrefix("note") }) == ["note \(edited)", "note \(lacking)"])
        #expect(try device.text(edited) == "typed since" && device.sync.keyMark() == nil)
        #expect(try await device.synced().conflictNoteIds.isEmpty)
    }

    // MARK: - The 30 days of the bin

    /// Another device took a note out of the bin again under version 1, which moved no hash. The bin is emptied by
    /// itself as the app is unlocked, and that must not delete the note for good for everybody: nobody asked for it.
    @Test(arguments: ["before", "while", "after"], [true, false])
    func emptyingTheBinByItselfKeepsWhatWasTakenOutElsewhere(_ when: String, isElsewhereToo: Bool) async throws {
        let (device, still) = (try SealedDevice.before(), "22222222-2222-4222-8222-222222222222")
        try device.old("my text", id: Self.id, SealedDevice.bins())
        try device.old("in the bin", id: still, SealedDevice.bins())
        try device.plant(Self.id, "my text", chain: [Self.one, Self.zero]) { $0.modifiedAt = "2026-05-20T10:00:00.000Z" }
        try device.plant(still, "in the bin", chain: [Self.one, Self.zero], SealedDevice.bins())
        let other = isElsewhereToo ? try device.anotherBefore() : nil
        try await other?.joins()
        func unlocks() throws -> Int { try device.notes.purgeOldDeletedNotes(olderThan: 0, key: SealedDevice.key) }

        if when == "before" { #expect(try unlocks() == 2) }
        device.server.change { $0.before = { when != "after" && $0.name == "v2/sync/pull" ? .status(500) : nil } }
        _ = await device.service.join(password: SealedDevice.password)
        device.server.change { $0.before = { _ in nil } }
        #expect(try device.sync.isJoined() && device.isComparing() == (when != "after"))
        if when == "while" { #expect(try unlocks() == 0 && device.deletion(Self.id) == nil) }

        try await device.synced()
        // What is still in the bin goes at the next unlock
        #expect(try unlocks() == (when == "before" ? 0 : 1))
        try await device.synced()
        try await other?.synced()
        #expect(try device.text(Self.id) == "my text" && device.textOnServer(Self.id) == "my text")
        #expect(try other == nil || other?.text(Self.id) == "my text")
        #expect(try device.text(still) == nil && device.textOnServer(still) == "deleted")
    }

    /// The unlock that empties the bin can come just as the joining is stored, and has then seen nothing of it.
    @Test func emptyingTheBinWaitsForAJoiningThatBeginsJustThen() throws {
        let device = try SealedDevice.before()
        try device.old("my text", id: Self.id, SealedDevice.bins())
        let (notes, purged) = (device.notes, OSAllocatedUnfairLock(initialState: Int?.none))
        let (isUnderWay, isOver) = (DispatchSemaphore(value: 0), DispatchSemaphore(value: 0))
        try device.write { db in
            Thread.detachNewThread {
                isUnderWay.signal()
                purged.withLock { $0 = nil }
                let count = try? notes.purgeOldDeletedNotes(olderThan: 0, key: SealedDevice.key)
                purged.withLock { $0 = count }
                isOver.signal()
            }
            isUnderWay.wait()
            // A look before its transaction would be over by now. Without this the test would only notice less often
            for _ in 0..<20_000 { sched_yield() }
            try db.execute(sql: "INSERT INTO sealed_sync (id, sync_key, generation, key_id, joining) VALUES (1, '', 1, '', '{}')")
        }
        isOver.wait()
        #expect(purged.withLock { $0 } == 0)
        #expect(try device.deletion(Self.id) == nil)
    }
}
