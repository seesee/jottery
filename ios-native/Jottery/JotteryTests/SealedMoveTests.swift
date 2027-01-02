import CryptoKit
import Foundation
import GRDB
import os
import Testing

@testable import Jottery

/// Moving an account to a new sealed copy. What the server has in the end is opened and held against what it had,
/// worked out apart from the move.
@Suite(.lettingGo)
struct SealedMoveTests {
    @Test("The notes of an account are sealed, and all of them are there") func anOldAccountIsMovedWhole() async throws {
        let device = try SealedDevice.toUpgrade()
        let old = device.oldAccount
        #expect(await device.upgrades().said == "done: joined")
        let moved = try await device.hasMoved(from: old)
        #expect(moved.items.count == 11 && moved.files == [ID(40): "file 40", ID(41): "file 41", ID(42): "file 42", ID(44): "file 44"])
        #expect(moved.text(ID(1)) == "\u{FEFF}# Title\nbody")
        #expect(try device.text(ID(4)) == "text \(ID(4))" && device.text(ID(3)) == "bin: text \(ID(3))")
        // Once the move has begun, version 1 is asked as by a client that knows the next one
        let requests = device.server.requests.drop { !$0.isStart }.filter { $0.route.first == "v1" }
        #expect(requests.count > 4 && requests.allSatisfy { $0.headers["Jottery-Format"] == "2" })
    }

    @Test("An account that gets another key has the same notes, and the key before opens none") func aSealedAccountGetsAnotherKey() async throws {
        let device = try SealedDevice.toReplace()
        let before = try await device.opened()
        #expect(await device.replaces(with: Quick.password).said == "done: joined")
        let after = try await device.opened()
        #expect(device.server.vault(of: device.account).generation == 2 && after.keys.keyId != before.keys.keyId)
        #expect(after.items.mapValues(\.body) == before.items.mapValues(\.body) && after.files == before.files)
        #expect(after.items.mapValues(\.blobs) == before.items.mapValues(\.blobs))
        for (name, item) in after.items {
            let was = try #require(before.items[name])
            #expect(item.ancestors.count == was.ancestors.count && item.noteId == was.noteId)
            #expect(Set([item.rev] + item.ancestors).isDisjoint(with: [was.rev] + was.ancestors))
        }
        for item in device.server.vault(of: device.account).items.values.map(\.item) {
            #expect((try? item.sealed.open(with: before.keys)) ?? nil == nil, "\(item.name)")
        }
        #expect(try device.text(ID(1)) == "first" && device.moveRows() == 0)
    }

    @Test("An account without any notes can be moved too") func anEmptyAccountIsMoved() async throws {
        let device = try SealedDevice.toUpgrade { _ in }
        #expect(await device.upgrades().said == "done: joined")
        #expect(try await device.hasMoved(from: OldAccount()).items.isEmpty)
    }

    @Test("An account of many pages is moved whole, and the person sees how far it is") func manyPagesAreMoved() async throws {
        let device = try SealedDevice.toUpgrade { old in for n in 100..<330 { try old.plantNote(ID(n)) } }
        let (old, told) = (device.oldAccount, OSAllocatedUnfairLock(initialState: [MoveProgress]()))
        var options = MoveOptions(purpose: .upgrade, password: Quick.password)
        options.onProgress = { [clock = device.clock] progress in
            told.withLock { $0.append(progress) }
            clock.pass(days: 0.1 / 86_400)
        }
        #expect(await device.moves(options).said == "done: joined")
        #expect(try await device.hasMoved(from: old).items.count == 230)
        #expect(told.withLock { $0.last } == MoveProgress(read: 230, of: 230, sent: 230, files: 0))
    }

    @Test("What only this device has is in the new copy, or goes up right after it", arguments: [true, false])
    func thisDeviceSyncsFirst(canSync: Bool) async throws {
        let device = try SealedDevice.toUpgrade()
        let id = try device.note("only here")
        if !canSync { device.server.change { $0.before = { $0.step == "POST v1/sync/push" ? FakeSealedServer.refuse(500) : nil } } }
        #expect(await device.upgrades().said == "done: joined")
        let steps = device.server.requests.map(\.step)
        let push = try #require(steps.firstIndex(of: "POST v1/sync/push")), start = try #require(steps.firstIndex(of: "POST v2/vault/next"))
        #expect(push < start)
        #expect(try await device.opened().text(id) == "only here")
    }

    // MARK: - Who can

    enum Who: String, CaseIterable, Sendable {
        case wrongPassword, changedElsewhere, noKey, foreignKey, unknownWrapping, tooManyIterations, unknownUser, synced, alreadyMoved
    }

    @Test("Nothing is sent by a device that can't read the account, or doesn't know that it can", arguments: Who.allCases)
    func whoCannotReadItSendsNothing(_ who: Who) async throws {
        let device = try who == .alreadyMoved ? SealedDevice.toReplace() : SealedDevice.toUpgrade()
        var (password, wanted) = (Quick.password, "")
        let other = SymmetricKey(data: Data(repeating: 8, count: 32))
        switch who {
        case .wrongPassword: (password, wanted) = (Quick.thirdPassword, "wrongPassword")
        case .changedElsewhere:
            try device.changeOld { $0.write(try device.oldKey(with: Quick.nextPassword)) }
            wanted = "needsPassword"
        case .noKey:
            device.changeOld { $0.forgetKey() }
            try device.write { try $0.execute(sql: "UPDATE sync_metadata SET last_sync_at = NULL") }
            // The first sync would come to an end, if there was one
            wanted = "stopped: noKey"
        case .foreignKey:
            let text = try CryptoService.serializeEncryptedJSON(CryptoService.encryptText("another's", key: other))
            var old = OldAccount()
            try old.plantNote(ID(1), content: text)
            try old.plantVersion(of: ID(1), 1, content: text)
            old.plantDeletion(ID(5))
            device.changeOld { $0 = old }
            wanted = "stopped: foreignKey"
        case .unknownWrapping:
            device.changeOld { $0.write("nothing that is known") }
            wanted = "stopped: unreadableKey"
        case .tooManyIterations:
            try device.changeOld { $0.write(try device.oldKey(with: Quick.password), iterations: 1_000_000_000) }
            wanted = "stopped: unreadableKey"
        case .unknownUser:
            try device.write { try $0.execute(sql: "UPDATE sync_metadata SET user_id = NULL") }
            wanted = "stopped: unknownUser"
        case .synced:
            // With no key there, it takes this vault's password
            device.changeOld { $0.forgetKey() }
            (password, wanted) = (Quick.nextPassword, "wrongPassword")
        case .alreadyMoved: wanted = "stopped: alreadyMoved"
        }
        // A sync would be an ordinary one, and says nothing of the move
        #expect(await device.upgrades(password).said == wanted)
        #expect(device.count { $0.step.contains("vault/next") } == 0)
        #expect(try device.moveRows() == 0)
    }

    @Test("An account without a stored key is moved by a device that has synced it") func anAccountWithoutAKeyIsMoved() async throws {
        let device = try SealedDevice.toUpgrade()
        device.changeOld { $0.forgetKey() }
        let old = device.oldAccount
        #expect(await device.upgrades().said == "done: joined")
        try await device.hasMoved(from: old)
    }

    @Test("Notes under this vault's key are moved, though the account's own is another") func whatEitherKeyOpensIsMoved() async throws {
        let (device, other) = (try SealedDevice.toUpgrade(), SymmetricKey(data: Data(repeating: 8, count: 32)))
        try device.changeOld { old in
            old.write(try device.oldKey(with: Quick.nextPassword, other))
            try old.plantNote(ID(8), content: CryptoService.serializeEncryptedJSON(CryptoService.encryptText("under the other", key: other)))
        }
        #expect(await device.upgrades(Quick.nextPassword).said == "done: joined, password differs")
        let moved = try await device.opened(with: Quick.nextPassword)
        #expect(moved.text(ID(8)) == "under the other" && moved.items.count == 12)
    }

    // MARK: - Used meanwhile

    @Test("Whoever writes all the time gets the account moved all the same") func anotherThatWritesMoreEachTimeIsNoReasonToStop() async throws {
        let (device, n) = (try SealedDevice.toUpgrade(), OSAllocatedUnfairLock(initialState: 0))
        let last = OSAllocatedUnfairLock(initialState: OldAccount())
        device.server.change {
            $0.before = { request in
                guard request.isCommit else { return nil }
                let round = n.withLock { $0 += 1; return $0 }
                if round <= 12 { try? device.changeOld { try $0.plantNote(ID(100 + round)) } }
                last.withLock { $0 = device.oldAccount }
                return nil
            }
        }
        #expect(await device.upgrades().said == "done: joined")
        #expect(try await device.hasMoved(from: last.withLock { $0 }).items.count == 23)
    }

    @Test("What another device adds, changes and deletes during the move is in the new copy") func whatAnotherDoesMeanwhileIsMoved() async throws {
        let (device, n) = (try SealedDevice.toUpgrade(), OSAllocatedUnfairLock(initialState: 0))
        let last = OSAllocatedUnfairLock(initialState: OldAccount())
        device.server.change {
            $0.before = { request in
                guard request.isCommit else { return nil }
                let round = n.withLock { $0 += 1; return $0 }
                try? device.changeOld { old in
                    switch round {
                    case 1:
                        try old.plantNote(ID(1), "changed")
                        try old.plantNote(ID(7))
                        try old.plantFiles([43])
                    case 2: old.plantDeletion(ID(2))
                    case 3: try old.plantVersion(of: ID(7), 1)
                    // Its history was sent before this
                    case 4: old.plantDeletion(ID(1))
                    default: break
                    }
                }
                last.withLock { $0 = device.oldAccount }
                return nil
            }
        }
        #expect(await device.upgrades().said == "done: joined")
        let moved = try await device.hasMoved(from: last.withLock { $0 })
        #expect(moved.text(ID(1)) == "deleted" && moved.text(ID(2)) == "deleted" && moved.files[ID(43)] == "file 43")
        #expect(moved.history(ID(1)).isEmpty)
    }

    @Test("A move doesn't go on for ever because another device never stops, and goes on from there later")
    func aHundredRefusalsEndIt() async throws {
        let device = try SealedDevice.toUpgrade { old in try old.plantNote(ID(1)) }
        device.server.change {
            $0.before = { request in
                if request.isCommit { device.changeOld { $0.touch(ID(1)) } }
                return nil
            }
        }
        #expect(await device.upgrades().said == "stopped: keepsChanging" && device.count(\.isCommit) == 100)
        device.isHonest()
        let sent = device.count(\.isItems)
        #expect(await device.upgrades().said == "done: joined" && device.count(\.isItems) == sent + 1)
    }

    @Test("Whoever knows the account's new password goes on with what was sent", arguments: [true, false])
    func aChangeOfThePasswordElsewhereIsAskedFor(isSame: Bool) async throws {
        let device = try SealedDevice.toUpgrade()
        device.changeOld { $0.lose("file \(ID(44))") }
        let old = device.oldAccount
        device.once(before: \.isCommit) {
            try device.changeOld { $0.write(try device.oldKey(with: isSame ? Quick.password : Quick.nextPassword)) }
            return nil
        }
        let first = await device.upgrades()
        guard !isSame else {
            // The same one, written again: nobody is asked
            #expect(first.said == "done: joined")
            return
        }
        #expect(first.said == "needsPassword")
        let (keyId, sent) = (try device.pendingKeyId, device.count { $0.isItems || $0.isFile })
        #expect(await device.upgrades(Quick.nextPassword).said == "done: joined, password differs")
        #expect(device.count { $0.isItems || $0.isFile } == sent)
        #expect(try await device.hasMoved(from: old, with: Quick.nextPassword).keys.keyId == keyId)
    }

    @Test("What is written here during the move goes up after it") func writingGoesOnMeanwhile() async throws {
        let (device, written) = (try SealedDevice.toUpgrade(), OSAllocatedUnfairLock(initialState: ""))
        device.once(before: \.isItems) {
            let id = try device.note("written meanwhile")
            written.withLock { $0 = id }
            return nil
        }
        #expect(await device.upgrades().said == "done: joined")
        #expect(try await device.opened().text(written.withLock { $0 }) == "written meanwhile")
    }

    @Test("Neither a sync nor another move runs beside a move, which nothing starts beside a sync") func itHoldsTheTurnOfASync() async throws {
        let device = try SealedDevice.toUpgrade()
        let others = OSAllocatedUnfairLock(initialState: [String]())
        device.once(before: \.isItems) { FakeSealedServer.refuse(503) }
        device.around.state.withLock {
            $0.whileWaiting = {
                let isBusy = if case .syncIsRunning(isIn: false) = await device.service.join(password: Quick.password) { true } else { false }
                let said = [await device.upgrades().said, await device.service.giveUpMove("x").said, isBusy ? "busy" : "joined"]
                others.withLock { $0 = said }
            }
        }
        #expect(await device.upgrades().said == "done: joined")
        #expect(others.withLock { $0 } == ["syncIsRunning", "syncIsRunning", "busy"])
    }

    @Test("A move waits for its turn while a sync runs") func itDoesNotStartBesideASync() async throws {
        let (device, said) = (try SealedDevice.toReplace(), OSAllocatedUnfairLock(initialState: ""))
        device.around.state.withLock {
            $0.typing = {
                let answer = await device.replaces().said
                said.withLock { $0 = answer }
            }
        }
        try await device.synced()
        #expect(said.withLock { $0 } == "syncIsRunning" && device.count(\.isStart) == 0)
    }

    // MARK: - A sealed one

    @Test("The password that was chosen opens the account, and the one before doesn't any more") func itGetsTheChosenPassword() async throws {
        let device = try SealedDevice.toReplace()
        #expect(await device.replaces(with: Quick.nextPassword).said == "done: joined, password differs")
        _ = try await device.opened(with: Quick.nextPassword)
        await #expect(throws: SealedDataError.wrongPassword) { _ = try await device.opened() }
    }

    @Test("Only the account's present password can have it moved") func itTakesThePasswordOfNow() async throws {
        let device = try SealedDevice.toReplace()
        #expect(await device.replaces(Quick.thirdPassword, with: Quick.password).said == "wrongPassword")
        try device.accountOpens(with: Quick.nextPassword)
        #expect(await device.replaces().said == "needsPassword" && device.count(\.isStart) == 0)
        #expect(await device.replaces(Quick.nextPassword, with: Quick.password).said == "done: joined")
        _ = try await device.opened()
    }

    @Test("A chosen password is kept, when another device changes the one before") func aChosenPasswordStays() async throws {
        let device = try SealedDevice.toReplace()
        device.once(before: \.isCommit) { try device.accountOpens(with: Quick.thirdPassword); return nil }
        #expect(await device.replaces(with: Quick.password).said == "needsPassword")
        #expect(await device.replaces(Quick.thirdPassword, with: Quick.password).said == "done: joined")
        _ = try await device.opened()
    }

    @Test("Notes, deletions and files that others send meanwhile are under the new key") func whatOthersPushMeanwhileIsMoved() async throws {
        let (device, n) = (try SealedDevice.toReplace(), OSAllocatedUnfairLock(initialState: 0))
        try device.plantFile(80, "nobody's")
        let hash = SealedDevice.hash
        device.server.change {
            $0.before = { request in
                guard request.isCommit else { return nil }
                do {
                    switch n.withLock({ $0 += 1; return $0 }) {
                    case 1:
                        try device.plant(ID(1), "second", chain: [hash("later"), hash("now")])
                        try device.plantFile(43, "late")
                    case 2: try device.plantDeletion(ID(2), chain: [hash("gone"), hash("bin")])
                    default: break
                    }
                } catch { Issue.record(error) }
                return nil
            }
        }
        #expect(await device.replaces().said == "done: joined")
        let moved = try await device.opened()
        #expect(moved.text(ID(1)) == "second" && moved.text(ID(2)) == "deleted")
        #expect(moved.files[ID(43)] == "late" && moved.files[ID(80)] == "nobody's")
    }

    @Test("A note whose history was sent and that is then deleted leaves none of it") func aNoteDeletedMeanwhileLeavesNothing() async throws {
        let device = try SealedDevice.toReplace()
        device.once(before: \.isCommit) {
            try device.plantDeletion(ID(1), chain: ["gone", "now"].map(SealedDevice.hash))
            device.server.vault(of: device.account) { vault in vault.items = vault.items.filter { !$0.value.item.isVersion } }
            return nil
        }
        #expect(await device.replaces().said == "done: joined")
        #expect(try await device.opened().items.keys.filter { $0.contains(ID(1)) } == ["note \(ID(1))"])
    }

    @Test("A file that arrives after the notes were read is in the copy, without the server having to ask for it")
    func aLateFileIsAskedForAgain() async throws {
        let (device, asked) = (try SealedDevice.toReplace(), OSAllocatedUnfairLock(initialState: 0))
        device.server.vault(of: device.account) { $0.blobs[ID(44)] = nil } // no note names it
        // The sync that comes first asks for it as well
        device.server.change {
            $0.after = { request, _ in
                guard request.method == "GET", request.route.last == ID(43), device.count(\.isStart) > 0 else { return nil }
                if asked.withLock({ $0 += 1; return $0 }) == 1 { try? device.plantFile(43, "late") }
                return nil
            }
        }
        #expect(await device.replaces().said == "done: joined")
        #expect(device.count(\.isCommit) == 1)
        #expect(try await device.opened().files[ID(43)] == "late")
    }

    @Test("What no page names is asked for by its name") func whatTheServerNamesIsAskedFor() async throws {
        let device = try SealedDevice.toReplace()
        try device.plant(ID(9), "hidden from the pull", chain: ["hidden"].map(SealedDevice.hash))
        device.server.change {
            $0.after = { request, reply in
                guard request.step == "POST v2/sync/pull" else { return nil }
                return reply.saying { page in page["items"] = (page["items"] as? [[String: Any]])?.filter { $0["id"] as? String != ID(9) } }
            }
        }
        #expect(await device.replaces().said == "done: joined")
        #expect(try await device.opened().text(ID(9)) == "hidden from the pull")
    }

    @Test("A note that can't be read at the server is asked about, and this device's good one goes up") func aDamagedNoteIsReplacedByThisDevices() async throws {
        let device = try SealedDevice.toReplace()
        try await device.synced()
        device.server.vault(of: device.account) { $0.items["note \(ID(1))"]?.item.data = WireItem.bytes(60) }
        let first = await device.replaces()
        #expect(first.asked.map(\.key.id) == [ID(1)] && first.asked.first?.isHeldHere == true && first.asked.first?.reason == .unreadable)
        #expect(await device.replaces(agreed: first.agreements).said == "done: joined, 1 left")
        #expect(try await device.opened().text(ID(1)) == "first")
    }

    @Test("An account with something that only a newer app knows is left as it is") func anUnknownKindEndsIt() async throws {
        let device = try SealedDevice.toReplace()
        device.server.plant(WireItem(kind: "later", id: ID(70)), in: device.account)
        #expect(await device.replaces().said == "updateApp")
        #expect(device.server.vault(of: device.account).move == nil && device.server.vault(of: device.account).generation == 1)
        #expect(try device.moveRows() == 0)
    }
}
