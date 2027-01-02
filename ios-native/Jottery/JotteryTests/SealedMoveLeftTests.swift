import CryptoKit
import Foundation
import GRDB
import os
import Testing

@testable import Jottery

/// What can't be moved as it is: it's asked about, left behind only in the state that the person has seen, and kept as a
/// copy if that's possible and wanted.
@Suite(.lettingGo)
struct SealedMoveLeftTests {
    /// Everything of an old account, and one of each that can't be converted.
    private static func make() throws -> SealedDevice {
        let device = try SealedDevice.toUpgrade { old in
            try old.plantMuch()
            try old.plantBad()
        }
        // What is deleted here has a date of now
        device.clock.set(Date())
        return device
    }

    /// Everything that is asked about. The file that no note names only turns up as the move is committed.
    private static func allShown(_ device: SealedDevice) async -> Set<MoveAgreement> {
        let first = await device.upgrades().agreements
        return await device.upgrades(agreed: first).agreements
    }

    private static func stored(_ device: SealedDevice) throws -> [NoteRecord] { try device.read { try NoteRecord.fetchAll($0) } }

    private static func names(_ agreed: Set<MoveAgreement>) -> [String] { agreed.map { "\($0.item.kind):\($0.item.id)" }.sorted() }

    @Test("Nothing is left behind before the person has seen exactly that") func itIsAskedFor() async throws {
        let device = try Self.make()
        let first = await device.upgrades()
        func item(_ kind: String, _ id: String) throws -> LeftItem { try #require(first.asked(kind, id)) }
        #expect(first.asked.count == 4 && first.asked.allSatisfy { !$0.isHeldHere && !$0.isGone && !$0.hasEarlier && !$0.entry.isEmpty })
        let broken = try item("note", ID(60))
        #expect(broken.reason == .unreadable && broken.field == "content" && broken.title == nil && broken.date != nil)
        let undated = try item("note", ID(61))
        #expect(undated.reason == .badDate && undated.field == "modifiedAt" && undated.title == "undated" && undated.date == nil)
        let named = try item("note", "my-note")
        #expect(named.reason == .badId && named.field == "id" && named.title == "Kept" && named.canCopy && !undated.canCopy)
        let version = try item("version", "my-note:1")
        #expect(version.reason == .badId && version.field == "noteId" && version.noteId == "my-note" && version.title == "text my-note at 1")
        #expect(device.count(\.isCommit) == 0)
        // A title is the person's own text
        let rows = try device.everything()["sealed_move_items"] ?? []
        #expect(rows.count > 15 && !["Kept", "undated", "Title"].contains { title in rows.contains { $0.contains(title) } })

        let shown = first.agreements
        #expect(await device.upgrades(agreed: Set(shown.dropFirst())).said == first.said)
        let second = await device.upgrades(agreed: shown)
        #expect(Self.names(second.agreements) == (Self.names(shown) + ["file:\(ID(62))"]).sorted())
        #expect(device.server.vault(of: device.account).state == "legacy")

        #expect(await device.upgrades(agreed: second.agreements).said == "done: joined, 5 left")
        let sent = try #require(device.server.requests.last(where: \.isCommit)?.committed?.leftBehind)
        #expect(sent.items?.count == 4 && sent.blobs == [ID(62)])
        let moved = try await device.opened()
        #expect(moved.items.keys.filter { !$0.contains("my-note") }.count == 12)
        #expect(moved.items["version \(ID(60)):1"] != nil && moved.files["my-file"] == "mine")
    }

    enum Changed: CaseIterable, Sendable { case note, version, file }

    @Test("Hours of work in a note aren't left behind because an earlier state of it was agreed to", arguments: Changed.allCases)
    func whatHasChangedSinceIsAskedForAgain(_ what: Changed) async throws {
        let device = try Self.make()
        let agreed = await Self.allShown(device)
        let edit: @Sendable () throws -> Void = {
            try device.changeOld { old in
                switch what {
                case .note: try old.plantNote(ID(61), "hours of work \(UUID())", created: "then", modified: "some day")
                case .version: try old.plantVersion(of: "my-note", 1, "another \(UUID())")
                case .file: old.plantFile(ID(62), Data("another".utf8))
                }
            }
        }
        try edit()
        let second = await device.upgrades(agreed: agreed).agreements
        let name = switch what { case .note: "note:\(ID(61))"; case .version: "version:my-note:1"; case .file: "file:\(ID(62))" }
        #expect(Self.names(second) == Self.names(agreed) && Self.names(second.subtracting(agreed)) == [name])
        // A server of version 1 never has another file under the same name while it's asked
        guard what != .file else { return }
        device.once(before: \.isCommit) { try edit(); return nil }
        let third = await device.upgrades(agreed: second).agreements
        #expect(Self.names(third.subtracting(second)) == [name] && device.server.vault(of: device.account).state == "legacy")
    }

    @Test("More that can't be moved by then is asked about") func moreIsAskedFor() async throws {
        let device = try Self.make()
        let agreed = await device.upgrades().agreements
        try device.changeOld { try $0.plantNote("another") }
        #expect(Self.names(await device.upgrades(agreed: agreed).agreements) == (Self.names(agreed) + ["note:another"]).sorted())
        #expect(device.count(\.isCommit) == 0)
    }

    @Test("The person is told that this device has a good one, which then goes up") func whatIsHeldHereIsSaid() async throws {
        let device = try SealedDevice.toUpgrade { _ in }
        let id = try device.note("good here")
        _ = try await device.service.sync()
        device.changeOld { $0.damage(id) }
        let first = await device.upgrades()
        #expect(first.asked("note", id)?.isHeldHere == true && first.asked("note", id)?.reason == .unreadable)
        #expect(await device.agreeing { await device.upgrades(agreed: $0) }.outcome.said == "done: joined, 1 left")
        #expect(try await device.opened().text(id) == "good here")
    }

    @Test("Nobody is asked about the history of a note that is deleted by then") func versionsOfADeletedNoteAreNoMatter() async throws {
        let device = try Self.make()
        let first = await device.upgrades()
        try device.changeOld { try $0.plantVersion(of: ID(4), 9, content: "{}") }
        #expect(await device.upgrades().asked("version", "\(ID(4)):9") != nil)
        device.changeOld { $0.plantDeletion(ID(4)) }
        #expect(await device.upgrades().agreements == first.agreements)
    }

    @Test("An account of which the only note is damaged says so, and not that it's somebody else's") func aDamagedNoteIsNoForeignKey() async throws {
        let device = try SealedDevice.toUpgrade { old in
            try old.plantNote(ID(1), content: "{}")
            old.plantDeletion(ID(5))
        }
        #expect(await device.upgrades().said == "asks: note:\(ID(1))")
    }

    @Test("What is left behind still has its title once the vault has another key") func titlesSurviveAnotherKey() async throws {
        let device = try SealedDevice.toUpgrade { old in
            try old.plantNote("my-note", "# Kept")
            try old.plantNote(ID(61), "undated", created: "then", modified: "some day")
        }
        #expect(Set(await device.upgrades().asked.compactMap(\.title)) == ["Kept", "undated"])
        let key = SymmetricKey(size: .bits256)
        var lock = try #require(try EncryptionRepository(db: device.db).get())
        lock.salt = "another"
        _ = try VaultReKeyService.reKey(database: device.db, from: SealedDevice.key, to: key, newMetadata: lock)
        let about = try device.read { try SyncRepository.leftBehind(in: $0) }.map { $0.about(key: key) }
        #expect(Set(about.compactMap(\.title)) == ["Kept", "undated"] && about.contains { $0.date != nil })
    }

    @Test("What was left behind is told too if the answer to the commit was lost") func itIsCountedWhenTheCommitIsFoundAgain() async throws {
        let device = try SealedDevice.toUpgrade { try $0.plantNote(ID(60), content: "{}"); try $0.plantNote(ID(1)) }
        let agreed = await device.upgrades().agreements
        await device.losesTheReply { await device.upgrades(agreed: agreed) }
        #expect(await device.upgrades().said == "done: joined, 1 left")
    }

    // MARK: - Copies

    @Test("A note that no sealed account can have is kept as another, with its history and files") func aNoteIsKeptAsACopy() async throws {
        let device = try Self.make()
        let agreed = await Self.allShown(device)
        #expect(try Self.stored(device).allSatisfy { $0.id == "my-note" || $0.id.hasSuffix("-1111-4111-8111-111111111111") })
        let outcome = await device.upgrades(agreed: agreed, copying: true)
        #expect(outcome.said == "done: joined, 5 left")
        let id = try #require(outcome.copiedNoteIds.first)
        let moved = try await device.opened()
        let blobs = try #require(moved.items["note \(id)"]?.blobs)
        let file = try #require(blobs.first { $0 != ID(40) })
        #expect(outcome.copiedNoteIds.count == 1 && blobs.count == 2 && moved.files[file] == "mine")
        #expect(moved.text(id) == "# Kept\n![f](attachment:\(file)) ![g](attachment:\(ID(40)))")
        #expect(moved.history(id).filter { !$0.hasPrefix("# Kept") } == ["text my-note at 1"])
        #expect(try device.text(id) == moved.text(id))
    }

    @Test("A note whose own id is good and that of a file isn't is kept as a copy too") func aNoteIsCopiedForAFile() async throws {
        let device = try SealedDevice.toUpgrade { old in
            try old.plantNote(ID(63), "see ![f](attachment:my-file)", files: [OldAccount.file("my-file")])
            try old.plantVersion(of: ID(63), 1)
            old.plantFile("my-file", try OldAccount.blob("mine"))
        }
        let asked = try #require(await device.upgrades().asked("note", ID(63)))
        #expect(asked.reason == .badId && asked.field == "attachments" && asked.canCopy)
        let (outcome, _, copied) = await device.agreeing { await device.upgrades(agreed: $0, copying: true) }
        #expect(outcome.said == "done: joined, 1 left")
        let (id, moved) = (try #require(copied.first), try await device.opened())
        let file = try #require(moved.items["note \(id)"]?.blobs.first)
        #expect(moved.text(id) == "see ![f](attachment:\(file))" && moved.files[file] == "mine")
        #expect(moved.history(id).contains("text \(ID(63)) at 1") && moved.items["note \(ID(63))"] == nil)
    }

    /// The ids were worked out by the web client's `legacySource`, from these very contents.
    @Test("A web client and this one make one copy of a note, not two") func aCopyHasTheIdThatWebGivesIt() async throws {
        let device = try SealedDevice.toUpgrade { old in
            let text = "# \"Kept\"\n\ttab \\ / é 🎉 \u{2028} \u{1} <b> ![f](attachment:my-file)"
            let file = AttachmentRef(id: "my-file", filename: try ChangeVault.sealed("fi/le \"1\".txt"), mimeType: "text/plain", size: 6, data: "my-file")
            let chain = [String(repeating: "a", count: 64)]
            try old.plantNote(
                "my-note", text, tags: ["wörk", "b\"c"], files: [file], created: "2026-03-01T09:00:00.000Z", modified: "2026-03-02T09:00:00+01:00", chain: chain,
                { note in
                    (note.syntaxLanguage, note.wordWrap, note.color) = ("markdown", true, "red")
                }, pinned: true
            )
            try old.plantNote("bare", "", created: "2026-03-01T09:00:00Z", modified: "2026-03-01T09:00:00Z") { ($0.contentHash, $0.hashChain) = (nil, nil) }
            try old.plantVersion(of: "my-note", 1, text, files: [file])
            try old.plantVersion(of: "my-note", 1, text, key: "odd", files: [file])
            old.plantFile("my-file", try OldAccount.blob("mine"))
        }
        let (outcome, _, copied) = await device.agreeing { await device.upgrades(agreed: $0, copying: true) }
        let (kept, bare) = ("fdcab813-01a6-4abb-a5af-f74751d60e2d", "cfe54bef-6291-4e31-8775-ee4ae2ca8232")
        #expect(outcome.said.hasPrefix("done: joined"), "\(outcome.said)")
        #expect(copied == [kept, bare])
        let account = try await device.opened()
        #expect(account.items["note \(kept)"]?.blobs == ["39f571c7-b8bd-4b79-b903-08f10c7f27a8"])
        #expect(account.items["version \(kept):1"] != nil && account.items["version f94e0937-fb70-4441-ac12-8bc9693cf0f6"] != nil)
    }

    /// The first one gives its move up, and the second one's goes through. `hasHash`: the note is from before they were kept.
    @Test("Nobody is asked about a note that two devices copied", arguments: [true, false], [true, false])
    func twoDevicesMakeOneCopy(hasHash: Bool, isSynced: Bool) async throws {
        let first = try SealedDevice.toUpgrade { old in
            try old.plantNote("my-note", "# Kept") { if !hasHash { ($0.contentHash, $0.hashChain) = (nil, nil) } }
            try old.plantVersion(of: "my-note", 1, hasHash: hasHash)
        }
        let second = try SealedDevice(on: first.server, as: first.server.account(like: first.account), joined: false)
        try second.isLocked(with: Quick.password)
        func goesOn(_ device: SealedDevice) async -> (said: String, copied: Set<String>) {
            let (outcome, _, copied) = await Self.goesOn(device, [])
            return (outcome.said, copied)
        }
        let isOver = OSAllocatedUnfairLock(initialState: false)
        first.server.change { $0.before = { request in
            request.isCommit && !isOver.withLock { let was = $0; $0 = true; return was } ? FakeSealedServer.refuse(403) : nil
        } }
        let made = await goesOn(first)
        #expect(made.said == "stopped: disabled" && made.copied.count == 1)
        #expect(await first.service.giveUpMove(try #require(try first.moveRecord).moveId).said == "gaveUp")
        if isSynced { _ = try await first.service.sync() }
        let moved = await goesOn(second)
        #expect(moved.said.hasPrefix("done: joined") && moved.copied == made.copied)
        guard case .joined(let outcome, _) = await first.service.join(password: Quick.password) else {
            Issue.record("the first one can't join")
            return
        }
        let copy = try #require(made.copied.first)
        #expect(try outcome.conflictNoteIds.isEmpty && first.conflict(copy) == nil)
        for device in [first, second, first] { try await device.synced() }
        #expect(try first.text(copy) == "# Kept" && second.conflict(copy) == nil)
        // A device also keeps the state that it sent, under version 1 for itself
        func texts(_ device: SealedDevice) throws -> [String] { try device.history(copy).map { try ChangeVault.opened($0.content) } }
        for texts in [try texts(first), try texts(second), try await first.opened().history(copy)] {
            #expect(texts.count { $0.hasPrefix("text") } == 1 && Set(texts).count == texts.count)
        }
    }

    /// A move that got as far as making the copy.
    private static func halfway() async throws -> (device: SealedDevice, agreed: Set<MoveAgreement>, copy: String) {
        let device = try make()
        let agreed = await allShown(device)
        device.once(before: \.isCommit) { FakeSealedServer.refuse(507, "storage_quota_exceeded") }
        let outcome = await device.upgrades(agreed: agreed, copying: true)
        #expect(outcome.said == "overQuota")
        device.isHonest()
        return (device, agreed, try #require(outcome.copiedNoteIds.first))
    }

    private static func goesOn(_ device: SealedDevice, _ agreed: Set<MoveAgreement>) async -> (outcome: MoveOutcome, agreed: Set<MoveAgreement>, copied: Set<String>) {
        await device.agreeing(agreed) { await device.upgrades(agreed: $0, copying: true) }
    }

    private static let edits: @Sendable (SealedDevice) throws -> Void = { device in
        try device.changeOld { old in
            try old.plantNote("my-note", "# Kept\nEDITED", chain: [SealedDevice.hash("edited")])
            try old.plantVersion(of: "my-note", 2, "IN BETWEEN")
        }
    }

    @Test("A copy is made once, and what the person did to it stays") func aCopyIsMadeOnce() async throws {
        let (device, agreed, copy) = try await Self.halfway()
        #expect(try device.stored(copy)?.needsSync == true)
        try device.edit(copy, "changed since")
        #expect(await device.service.giveUpMove(try #require(try device.moveRecord).moveId).said == "gaveUp")
        #expect(await device.upgrades(agreed: agreed, copying: true).said == "done: joined, 5 left")
        #expect(try await device.opened().text(copy) == "changed since")
        let kept = try Self.stored(device).filter { (try? ChangeVault.opened($0.content))?.hasPrefix("# Kept") == true }
        #expect(kept.allSatisfy { $0.id == "my-note" }, "\(kept.map(\.id))")
    }

    enum Again: CaseIterable, Sendable { case givenUp, forgotten }

    /// The record of the move is new by then, and the copy isn't. `isFull`: version 1 takes nothing of this device any
    /// more, so what goes over the person's text here goes over the only one there is.
    @Test("What the person wrote in a copy is there after another move, also if its note was changed", arguments: Again.allCases, [false, true])
    func aTouchedCopyOutlivesItsMove(_ again: Again, isFull: Bool) async throws {
        let (device, agreed, first) = try await Self.halfway()
        switch again {
        case .givenUp: #expect(await device.service.giveUpMove(try #require(try device.moveRecord).moveId).said == "gaveUp")
        case .forgotten: device.server.vault(of: device.account) { $0.move = nil }
        }
        if !isFull { try device.edit(first, "hours of work") }
        let (isTyped, isEdited) = (OSAllocatedUnfairLock(initialState: !isFull), OSAllocatedUnfairLock(initialState: false))
        device.server.change {
            $0.before = { request in
                if isFull, request.step == "POST v1/sync/push" { return FakeSealedServer.refuse(507, "storage_quota_exceeded") }
                do {
                    if request.isItems, !isTyped.withLock({ let was = $0; $0 = true; return was }) { try device.edit(first, "hours of work") }
                    if request.isCommit, !isEdited.withLock({ let was = $0; $0 = true; return was }) { try Self.edits(device) }
                } catch { Issue.record(error) }
                return nil
            }
        }
        let (outcome, _, copied) = await Self.goesOn(device, agreed)
        #expect(outcome.said.hasPrefix("done: joined"))
        #expect(try device.text(first) == "hours of work")
        let second = try #require(copied.first { $0 != first })
        #expect(try device.text(second) == "# Kept\nEDITED")
    }

    /// Once it was at the server, that says so even after the move was given up.
    @Test("A copy that the person has deleted for good isn't made again", arguments: [true, false]) func aDeletedCopyStaysDeleted(isGivenUp: Bool) async throws {
        let (device, agreed, copy) = try await Self.halfway()
        if isGivenUp {
            _ = try await device.service.sync()
            #expect(await device.service.giveUpMove(try #require(try device.moveRecord).moveId).said == "gaveUp")
        }
        try device.notes.permanentlyDelete(id: copy)
        #expect(await device.upgrades(agreed: agreed, copying: true).said == "done: joined, 5 left")
        #expect(try device.stored(copy) == nil)
    }

    @Test("What is written in a note after it was copied is in the copy") func aCopyFollowsItsNote() async throws {
        let (device, agreed, copy) = try await Self.halfway()
        try Self.edits(device)
        #expect(await device.upgrades(agreed: agreed, copying: true).asked("note", "my-note")?.copiedTo == nil)
        let (outcome, _, copied) = await Self.goesOn(device, agreed)
        #expect(outcome.said == "done: joined, 6 left" && copied == [copy])
        let moved = try await device.opened()
        #expect(moved.text(copy) == "# Kept\nEDITED" && moved.history(copy).contains("IN BETWEEN") && moved.history(copy).contains("text my-note at 1"))
        #expect(try device.text(copy) == "# Kept\nEDITED")
    }

    enum Touched: CaseIterable, Sendable { case typed, binned, pinned, deleted }

    /// Whether long before, or between the copy's reading and its storing.
    @Test("Neither the person's text in a copy is overwritten, nor what was written in its note", arguments: Touched.allCases, [false, true])
    func aTouchedCopyStays(_ how: Touched, isJustBefore: Bool) async throws {
        let (device, agreed, first) = try await Self.halfway()
        let touch: @Sendable () throws -> Void = {
            switch how {
            case .typed: try device.edit(first, "mine")
            case .binned: try device.notes.softDelete(id: first, key: SealedDevice.key)
            case .pinned: try device.notes.togglePin(id: first, key: SealedDevice.key)
            case .deleted: try device.notes.permanentlyDelete(id: first)
            }
        }
        if !isJustBefore { try touch() }
        try Self.edits(device)
        // The same, once the new state has been shown
        let shown = agreed.union(await device.upgrades(agreed: agreed, copying: true).agreements)
        let isOver = OSAllocatedUnfairLock(initialState: false)
        if isJustBefore {
            device.around.state.withLock {
                $0.passes = { moment in
                    // The whole account is read for the copy once the new one is all there, and then it's stored
                    let last = device.server.requests.suffix(2).map(\.step)
                    guard moment == .beforeStoring, last == ["GET v2/vault/next", "POST v1/sync/pull"], !isOver.withLock({ $0 }) else { return }
                    isOver.withLock { $0 = true }
                    try touch()
                }
            }
        }
        let (outcome, _, copied) = await Self.goesOn(device, shown)
        if isJustBefore { #expect(isOver.withLock { $0 }) }
        #expect(outcome.said == "done: joined, 6 left")
        let second = try #require(copied.first { $0 != first })
        #expect(try device.text(second) == "# Kept\nEDITED")
        let text = try device.text(first)
        switch how {
        case .typed: #expect(text == "mine")
        case .binned: #expect(text?.hasPrefix("bin: # Kept\n!") == true)
        case .pinned: #expect(text?.hasPrefix("# Kept\n!") == true)
        case .deleted: #expect(text == nil)
        }
    }

    @Test("A change of a note as the move is committed is asked about, and then in the copy") func aChangeAtTheCommitIsInTheCopy() async throws {
        let (device, agreed, copy) = try await Self.halfway()
        device.once(before: \.isCommit) { try Self.edits(device); return nil }
        let (outcome, all, _) = await Self.goesOn(device, agreed)
        #expect(outcome.said == "done: joined, 6 left" && all.count { $0.item.id == "my-note" } == 2)
        #expect(try device.text(copy) == "# Kept\nEDITED")
    }

    /// The device that has the file sends it while the move runs. Nothing else of the note's has changed.
    @Test("A file that reaches the server after its note was copied is in the copy", arguments: [false, true])
    func aLateFileIsInTheCopy(isOfAVersion: Bool) async throws {
        let device = try SealedDevice.toUpgrade { old in
            let file = [try OldAccount.file("my-file")]
            try old.plantNote("my-note", "see ![f](attachment:my-file)", files: isOfAVersion ? [] : file)
            try old.plantVersion(of: "my-note", 1, files: isOfAVersion ? file : [])
        }
        device.once(before: \.isCommit) {
            try device.changeOld { old in
                old.plantFile("my-file", try OldAccount.blob("mine"))
                old.touch("my-note")
            }
            return nil
        }
        let (outcome, _, copied) = await Self.goesOn(device, [])
        #expect(outcome.said.hasPrefix("done: joined"))
        let (id, moved) = (try #require(copied.first), try await device.opened())
        let name = isOfAVersion ? "version \(id):1" : "note \(id)"
        let file = try #require(moved.items[name]?.blobs.first)
        #expect(copied.count == 1 && moved.files[file] == "mine")
    }

    /// Nothing names them yet, and the app's tidying up takes what nothing names.
    @Test("A copy's files that are cleared away before the copy is there are fetched again") func aCopysFilesAreThere() async throws {
        let device = try Self.make()
        let agreed = await Self.allShown(device)
        let isOver = OSAllocatedUnfairLock(initialState: false)
        device.around.state.withLock {
            $0.passes = { moment in
                guard moment == .afterStoring, !isOver.withLock({ $0 }) else { return }
                try device.write { db in
                    try db.execute(sql: "DELETE FROM attachments WHERE uploaded = 0 AND NOT EXISTS (SELECT 1 FROM notes WHERE instr(notes.attachments, attachments.id))")
                    if db.changesCount > 0 { isOver.withLock { $0 = true } }
                }
            }
        }
        let outcome = await device.upgrades(agreed: agreed, copying: true)
        #expect(isOver.withLock { $0 } && outcome.said.hasPrefix("done: joined"))
        let (id, moved) = (try #require(outcome.copiedNoteIds.first), try await device.opened())
        let files = try #require(moved.items["note \(id)"]?.blobs)
        #expect(files.count == 2 && files.allSatisfy { moved.files[$0] != nil })
    }

    @Test("A version that came later is in the copy, whatever the person wrote in that") func aLaterVersionIsInTheCopy() async throws {
        let (device, agreed, copy) = try await Self.halfway()
        try device.edit(copy, "mine")
        try device.changeOld { try $0.plantVersion(of: "my-note", 2, "IN BETWEEN") }
        #expect(await Self.goesOn(device, agreed).outcome.said == "done: joined, 6 left")
        let moved = try await device.opened()
        #expect(moved.text(copy) == "mine" && moved.history(copy).contains("IN BETWEEN"))
    }
}
