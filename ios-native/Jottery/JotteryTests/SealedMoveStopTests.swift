import Foundation
import GRDB
import os
import Testing

@testable import Jottery

/// A move with everything in it, to which something happens after each of its requests and each of its transactions, one
/// at a time: the app is closed there, and the same device goes on or another takes over; another device writes; the
/// password is changed. The points are counted as it goes, not listed here.
///
/// These take longer than others, as each has a whole account moved once or twice for every point.
@Suite(.lettingGo)
struct SealedMoveStopTests {
    enum Purpose: CaseIterable, Sendable {
        case upgrade, replace

        var generation: Int { self == .upgrade ? 1 : 2 }
    }

    /// An account with everything, and a device that also has a note that only it has.
    private static func make(_ purpose: Purpose) throws -> SealedDevice {
        let device = switch purpose {
        case .upgrade: try SealedDevice.toUpgrade { try $0.plantMuch(); try $0.plantBad() }
        case .replace: try SealedDevice.toReplace()
        }
        var mine = try device.record(ID(7), "only here", chain: [SealedDevice.hash("mine")])
        (mine.needsSync, mine.syncHash, mine.syncedAt) = (true, nil, nil)
        try device.write { [mine] in try mine.insert($0) }
        return device
    }

    private static func runs(
        _ purpose: Purpose, _ device: SealedDevice, with password: String = Quick.password, takingOver: Bool = false
    ) async -> MoveOutcome {
        await device.agreeing { agreed in
            switch purpose {
            case .upgrade: await device.upgrades(password, agreed: agreed, copying: true, takingOver: takingOver)
            case .replace:
                await device.moves(MoveOptions(purpose: .replaceKey(newPassword: nil), password: password, takeOver: takingOver, agreed: agreed))
            }
        }.outcome
    }

    // MARK: - The points

    private final class Points: Sendable {
        struct State: Sendable { var count = 0, requests = 0, isClosed = false }
        let state = OSAllocatedUnfairLock(initialState: State())

        struct Closed: Error {}

        /// Whether it's the one.
        func pass(_ point: Int, isRequest: Bool) -> Bool {
            state.withLock { state in
                state.count += 1
                if isRequest { state.requests += 1 }
                return state.count == point
            }
        }

        var count: Int { state.withLock(\.count) }
        var requests: Int { state.withLock(\.requests) }
        var isClosed: Bool { state.withLock(\.isClosed) }
        func close() { state.withLock { $0.isClosed = true } }
    }

    /// Have `act` happen after the request or transaction of this number. With none the app is closed there: no reply
    /// gets here any more, and nothing is stored.
    private static func at(
        _ point: Int, of device: SealedDevice, _ act: (@Sendable () throws -> Void)? = nil
    ) -> Points {
        let points = Points()
        @Sendable func pass(isRequest: Bool) {
            guard !points.isClosed, points.pass(point, isRequest: isRequest) else { return }
            guard let act else { return points.close() }
            do { try act() } catch { Issue.record(error, "point \(point)") }
        }
        device.server.change {
            $0.before = { _ in points.isClosed ? .failure(.networkConnectionLost) : nil }
            $0.after = { _, _ in
                pass(isRequest: true)
                return points.isClosed ? .failure(.networkConnectionLost) : nil
            }
        }
        device.around.state.withLock {
            $0.passes = { moment in
                if moment == .afterStoring { pass(isRequest: false) }
                if points.isClosed { throw Points.Closed() }
            }
            $0.whileWaiting = { if points.isClosed { await device.service.stop() } }
        }
        return points
    }

    private static func letGo(_ device: SealedDevice) {
        device.isHonest()
        device.around.state.withLock { ($0.passes, $0.whileWaiting) = ({ _ in }, {}) }
    }

    /// Every point of a whole run, one after the other.
    private static func atEvery(_ body: (Int) async throws -> (points: Points, isOver: Bool)) async throws {
        var requests = 0
        for point in 1... {
            let (points, isOver) = try await body(point)
            requests = points.requests
            guard !isOver else {
                #expect(point > 30 && requests > 15)
                return
            }
        }
    }

    // MARK: - The end

    private static func isIn(_ purpose: Purpose, _ device: SealedDevice) throws -> Bool {
        try device.read { try SyncRepository.joining(in: $0)?.generation ?? 0 } >= purpose.generation && device.moveRecord == nil
    }

    /// The app starts again, and comes to where it would have been.
    private static func goesOn(_ purpose: Purpose, _ device: SealedDevice, _ label: String) async throws {
        if try !isIn(purpose, device) {
            let said = await runs(purpose, device).said
            #expect(said.hasPrefix("done: joined") && !said.contains("differs"), "\(label): \(said)")
        }
        for _ in 1...2 { try await device.synced() }
        let pushes = try await device.pushed { try await device.synced() }
        #expect(pushes.isEmpty, "\(label)")
    }

    /// What the account says to everybody, and what this device has of it, without what is made under the key.
    private static func everything(_ device: SealedDevice, with password: String = Quick.password) async throws -> [String] {
        let account = try await device.opened(with: password)
        // Made anew by each run: tokens, the time of now and the ids of versions of this device's
        func known(_ text: String) -> String {
            let text = text.contains(ID(7)) ? text.replacing(/[0-9a-f]{8}-[0-9a-f]{4}-4(?!111-8111)[0-9a-f-]{21}/, with: "an id") : text
            return text.replacing(/"[\w-]{22}"/, with: "a token").replacing(/syncedAt: "[^"]*"/, with: "synced").replacing(/:local:[\w-]+/, with: ":local")
        }
        // What only this device has gets another revision each time that it's held against the account
        let items = account.items.map { name, item in
            known("\(name): \(item.body) \(item.blobs) \(item.noteId ?? "")") + (name.contains(ID(7)) ? "" : " \(item.ancestors.count)")
        }
        let notes = try device.read { try NoteRecord.fetchAll($0) }.map { note in
            "\(note.id) here: \((try? ChangeVault.opened(note.content)) ?? "?") \(note.deleted) \(note.needsSync)"
        }
        let versions = try device.read { try String.fetchAll($0, sql: "SELECT note_id || ' ' || version_key FROM note_versions") }.map { "\($0) here" }
        let files = account.files.map { "file \($0): \($1)" } + (try device.files.listBlobIds().map { "file \($0) here" })
        return (items + notes + versions.map(known) + files).sorted() + ["\(try device.moveRows()) rows"]
    }

    private static func differences(_ one: [String], _ other: [String]) -> [String] {
        one.filter { !other.contains($0) }.map { "+ \($0)" } + other.filter { !one.contains($0) }.map { "- \($0)" }
    }

    private static func undisturbed(_ purpose: Purpose) async throws -> [String] {
        let device = try make(purpose)
        try await goesOn(purpose, device, "undisturbed")
        return try await everything(device)
    }

    private static func expect(_ device: SealedDevice, is wanted: [String], _ label: String) async throws {
        let found = try await everything(device)
        #expect(found == wanted, "\(label): \(differences(found, wanted))")
    }

    // MARK: -

    @Test("An app that is closed at any moment of a move, and closed again, loses and doubles nothing", .timeLimit(.minutes(5)), arguments: Purpose.allCases)
    func aStopAtAnyPointChangesNothing(_ purpose: Purpose) async throws {
        let wanted = try await Self.undisturbed(purpose)
        try await Self.atEvery { point in
            var device = try Self.make(purpose)
            let points = Self.at(point, of: device)
            _ = await Self.runs(purpose, device)
            Self.letGo(device)
            device = device.reopened()
            // And once more, somewhere else
            if points.isClosed, point % 2 == 0, try !Self.isIn(purpose, device) {
                let again = Self.at(point * 7 % 23 + 1, of: device)
                _ = await Self.runs(purpose, device)
                Self.letGo(device)
                if again.isClosed { device = device.reopened() }
            }
            try await Self.goesOn(purpose, device, "point \(point)")
            try await Self.expect(device, is: wanted, "point \(point)")
            return (points, !points.isClosed)
        }
    }

    @Test("A move that was stopped anywhere can be given up, or has gone through", .timeLimit(.minutes(5)), arguments: Purpose.allCases)
    func itCanBeGivenUpAtAnyPoint(_ purpose: Purpose) async throws {
        let wanted = try await Self.undisturbed(purpose)
        var ends: [String: Int] = [:]
        try await Self.atEvery { point in
            var device = try Self.make(purpose)
            let state = device.server.vault(of: device.account).state
            let points = Self.at(point, of: device)
            _ = await Self.runs(purpose, device)
            Self.letGo(device)
            device = device.reopened()
            if let moveId = try device.moveRecord?.moveId {
                let end = await device.service.giveUpMove(moveId).said
                ends[end, default: 0] += 1
                let vault = device.server.vault(of: device.account)
                if end == "gaveUp" { #expect(try vault.state == state && vault.move == nil && device.moveRows() == 0, "point \(point)") }
            }
            try await Self.goesOn(purpose, device, "point \(point)")
            try await Self.expect(device, is: wanted, "point \(point)")
            return (points, !points.isClosed)
        }
        #expect(Set(ends.keys) == ["gaveUp", "committed"] && ends["gaveUp"]! > 10 && ends["committed"]! > 1, "\(ends)")
    }

    @Test("A move that was stopped anywhere can be finished by another device, whose account the first one joins", .timeLimit(.minutes(5)),
          arguments: Purpose.allCases)
    func anotherCanTakeItOverAtAnyPoint(_ purpose: Purpose) async throws {
        let wanted = try await Self.undisturbed(purpose)
        var (seen, again): (Set<String>, Int) = ([], 0)
        try await Self.atEvery { point in
            var device = try Self.make(purpose)
            let other = try SealedDevice(on: device.server, as: device.server.account(like: device.account), joined: purpose == .replace)
            try other.isLocked(with: Quick.password)
            let points = Self.at(point, of: device)
            _ = await Self.runs(purpose, device)
            Self.letGo(device)
            device = device.reopened()

            func finishes(_ one: SealedDevice, takingOver: Bool) async throws {
                let said = await Self.runs(purpose, one, takingOver: takingOver).said
                seen.insert(said)
                guard !said.hasPrefix("done: joined") else { return }
                // Its own commit can have been under way as it was closed, which nobody will ever know
                #expect(["stopped: needsKey", "stopped: needsKey, may be done"].contains(said), "point \(point)")
                guard case .joined(_, passwordDiffers: false) = await one.service.join(password: Quick.password) else {
                    Issue.record("point \(point): it doesn't join")
                    return
                }
            }
            device.server.change { $0.now += 16 * 60 }
            try await finishes(other, takingOver: true)
            try await other.synced()
            if try !Self.isIn(purpose, device) { try await finishes(device, takingOver: false) }
            for _ in 1...2 { try await device.synced() }
            // What the first has copied, the second has under the same ids
            func all(_ lines: [String]) -> Set<String> {
                Set(lines.filter { !$0.contains(" here") }.map { $0.replacing(/parentHash: .*?extra/, with: "").replacing(/\ \d+$/, with: "") })
            }
            let (found, whole) = (all(try await Self.everything(device)), all(wanted))
            #expect(whole.subtracting(found).isEmpty, "point \(point): \(whole.subtracting(found))")
            // As after any joining, what was sent before it without an answer is sent again, and that state is then history too
            let more = found.subtracting(whole)
            again += more.count
            #expect(more.allSatisfy { $0.hasPrefix("version ") && $0.contains("# Kept") }, "point \(point): \(more)")
            return (points, !points.isClosed)
        }
        #expect(seen.contains("stopped: needsKey") && seen.contains { $0.hasPrefix("done: joined") } && again <= 1)
    }

    @Test("Whatever another device sends during a move, and the server takes, is in the new copy", .timeLimit(.minutes(5)), arguments: Purpose.allCases)
    func whatIsSentAtAnyPointIsMoved(_ purpose: Purpose) async throws {
        var sent = 0
        try await Self.atEvery { point in
            let device = try Self.make(purpose)
            let isSent = OSAllocatedUnfairLock(initialState: false)
            let points = Self.at(point, of: device) {
                // Later it's refused, and goes up once that device has joined
                guard device.server.vault(of: device.account).generation < purpose.generation else { return }
                isSent.withLock { $0 = true }
                switch purpose {
                case .upgrade:
                    try device.changeOld { old in
                        try old.plantNote(ID(1), "theirs", chain: ["theirs", "note-00000001"].map(SealedDevice.hash))
                        try old.plantNote(ID(90), "another")
                        try old.plantFiles([43])
                    }
                case .replace:
                    try device.plant(ID(1), "theirs", chain: ["theirs", "now"].map(SealedDevice.hash))
                    try device.plant(ID(90), "another", chain: [SealedDevice.hash("another")])
                }
            }
            let said = await Self.runs(purpose, device).said
            #expect(said.hasPrefix("done: joined"), "point \(point): \(said)")
            if isSent.withLock({ $0 }) {
                sent += 1
                let account = try await device.opened()
                #expect(account.text(ID(1)) == "theirs" && account.text(ID(90)) == "another", "point \(point)")
                if purpose == .upgrade { #expect(account.files[ID(43)] == "file 43", "point \(point)") }
            }
            return (points, points.count < point)
        }
        #expect(sent > 15)
    }

    @Test("A password that is changed here during a move opens the account after it, and this vault", .timeLimit(.minutes(5)), arguments: Purpose.allCases)
    func thePasswordCanBeChangedAtAnyPoint(_ purpose: Purpose) async throws {
        try await Self.atEvery { point in
            let device = try Self.make(purpose)
            let points = Self.at(point, of: device) { try device.changesPassword(to: Quick.nextPassword) }
            var said = await Self.runs(purpose, device).said
            Self.letGo(device)
            let isChanged = points.count >= point
            if isChanged, said.contains("needsPassword") || said.contains("wrongPassword") {
                said = await Self.runs(purpose, device, with: Quick.nextPassword).said
            }
            #expect(said.hasPrefix("done: joined") && !said.contains("differs"), "point \(point): \(said)")
            // As the next unlock has it
            let password = isChanged ? Quick.nextPassword : Quick.password
            for _ in 1...2 { try await device.synced() }
            _ = try? await device.service.sealedVault().sendOwedKey(password: password)
            _ = try await device.opened(with: password)
            #expect(try device.lockState() == "the same", "point \(point)")
            return (points, !isChanged)
        }
    }
}
