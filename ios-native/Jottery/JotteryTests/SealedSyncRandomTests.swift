import CryptoKit
import Foundation
import GRDB
import os
import Testing

@testable import Jottery

/// One note, three devices, and a fourth that changes it on the server in the middle of a sync. What
/// the users do, when, and where the app is closed, is drawn from a seed, so a run that fails
/// does so again. `RANDOM_SEEDS=from-to` runs others than the usual ones.
struct SealedSyncRandomTests {
    private static let key = SealedDevice.key
    private static let id = "00000000-0000-4000-8000-000000000001"

    private struct Closed: Error {}

    /// SplitMix64
    private struct Seeded: RandomNumberGenerator {
        var state: UInt64
        mutating func next() -> UInt64 {
            state &+= 0x9E37_79B9_7F4A_7C15
            var value = state
            value = (value ^ (value >> 30)) &* 0xBF58_476D_1CE4_E5B9
            value = (value ^ (value >> 27)) &* 0x94D0_49BB_1331_11EB
            return value ^ (value >> 31)
        }
    }

    /// What one user has done, by device.
    private struct User: Sendable {
        let name: String
        let device: SealedDevice
        /// The text that was typed last. Nil once the note was deleted for good by hand.
        var last: String?
        /// The note as an editor loaded it, and as a backup has it, some time ago.
        var loaded: NoteEditorFields?
        var backup: NoteRecord?
    }

    private enum Act: CaseIterable, Sendable {
        case type, typeOn, pin, bin, restore, purge, importOver, load, saveLoaded, backUp, restoreBackup, attach
    }

    /// Everything that the closures of a run share, on whichever thread they are called.
    private struct Run: Sendable {
        var random: Seeded
        var users: [User]
        var count = 0
        var log: [String] = []
        /// How many more things happen during this sync, and the step it's closed at.
        var budget = 0
        var steps = 0
        var closesAt: Int?
        var isActing = false
        /// A file that was deleted for good before it went up can't be anywhere.
        var hasPurged = false

        mutating func act(_ act: Act, by who: Int) throws {
            let device = users[who].device
            let note = try device.stored(id)
            count += 1
            let text = "\(users[who].name)\(count)"
            log.append("\(users[who].name) \(act)")
            switch act {
            case .type:
                guard let note, !note.deleted else { return }
                try device.edit(id, text)
                users[who].last = text
            case .typeOn:
                // More saves than a chain has room for, over a few of these
                guard let note, !note.deleted else { return }
                for save in 1...Int.random(in: 15...60, using: &random) { try device.edit(id, "\(text).\(save)") }
                try device.edit(id, text)
                users[who].last = text
            case .pin: if note != nil { try device.notes.togglePin(id: id, key: key) }
            case .bin: if note?.deleted == false { try device.notes.softDelete(id: id, key: key) }
            case .restore: if note?.deleted == true { try device.notes.restore(id: id, key: key) }
            case .purge:
                guard note != nil else { return }
                try device.notes.permanentlyDelete(id: id, key: key)
                users[who].last = nil
                hasPurged = true
            case .importOver:
                var imported = try device.record(id, text, chain: [SyncKeys.newToken()])
                (imported.contentHash, imported.parentHash, imported.hashChain, imported.syncHash) = (nil, nil, nil, nil)
                (imported.needsSync, imported.syncedAt) = (true, nil)
                try device.notes.recordImport(imported, key: key)
                users[who].last = text
            case .load: users[who].loaded = try device.notes.get(id: id, key: key).map(NoteEditorFields.init)
            case .saveLoaded:
                // The editor saves to what it loaded, however long ago that was
                guard let loaded = users[who].loaded, note?.deleted == false,
                      let latest = try device.notes.get(id: id, key: key) else { return }
                var edit = loaded
                edit.content = text
                try device.notes.update(edit.applied(to: latest), over: .fields(loaded), key: key)
                users[who].loaded = edit
                users[who].last = text
            case .backUp: users[who].backup = note
            case .restoreBackup:
                guard var backup = users[who].backup else { return }
                // Half of them are newer than what is here
                if Bool.random(using: &random) { backup.modifiedAt = "2030-01-01T00:00:00.000Z" }
                if try device.notes.restore([backup], key: key).restored == 1 {
                    users[who].last = try ChangeVault.opened(backup.content)
                }
            case .attach:
                guard note?.deleted == false else { return }
                try device.notes.addAttachment(noteId: id, ref: device.file(text), key: key)
            }
        }

        /// Another client of the account edits the note, or deletes it.
        mutating func actOnServer(deletes: Bool) throws {
            let device = users[0].device
            let chain: [String]
            switch try device.onServer("note", id) {
            case .note(let body): chain = body.hashChain
            case .deletion(let body): chain = body.hashChain
            default: return
            }
            count += 1
            log.append(deletes ? "server deletes" : "server edits")
            if deletes {
                try device.plantDeletion(id, chain: [SyncKeys.newToken()] + chain.prefix(49))
            } else {
                try device.plant(id, "server\(count)", chain: [SyncKeys.newToken()] + chain.prefix(49))
            }
        }

        /// Something may happen between two steps of a sync. Returns whether the app is closed there.
        mutating func pass(by who: Int) -> Bool {
            guard !isActing else { return false }
            steps += 1
            if let closesAt, steps >= closesAt { return true }
            guard budget > 0, Int.random(in: 0..<8, using: &random) == 0 else { return false }
            budget -= 1
            isActing = true
            defer { isActing = false }
            log.append("@\(steps)")
            do {
                if Int.random(in: 0..<4, using: &random) == 0 {
                    try actOnServer(deletes: Bool.random(using: &random))
                } else {
                    try act(Act.allCases.randomElement(using: &random)!, by: who)
                }
            } catch {
                log.append("! \(error)")
            }
            return false
        }
    }

    private static func sync(_ who: Int, in run: OSAllocatedUnfairLock<Run>) async throws {
        let device = run.withLock { run in
            run.budget = 3
            run.steps = 0
            run.closesAt = Int.random(in: 0..<5, using: &run.random) < 2 ? Int.random(in: 1...30, using: &run.random) : nil
            run.log.append("\(run.users[who].name) syncs\(run.closesAt.map { ", closed at \($0)" } ?? "")")
            return run.users[who].device.reopened()
        }
        device.server.change { state in
            state.before = { _ in run.withLock { $0.pass(by: who) } ? .failure(.networkConnectionLost) : nil }
            state.after = { _, _ in run.withLock { $0.pass(by: who) } ? .failure(.networkConnectionLost) : nil }
        }
        device.around.state.withLock { around in
            around.passes = { _ in if run.withLock({ $0.pass(by: who) }) { throw Closed() } }
            // Before a page or the server's side is stored, which is a good time to settle a conflict
            around.typing = {
                guard run.withLock({ Int.random(in: 0..<3, using: &$0.random) == 0 }) else { return }
                try? await settle(who, on: device, in: run)
            }
        }
        let outcome = try await device.syncing()
        device.server.change { ($0.before, $0.after) = ({ _ in nil }, { _, _ in nil }) }
        // They hold the run, which holds the device, and its database would stay open
        device.around.state.withLock { $0 = SealedDevice.Around.State() }
        let wasClosed = run.withLock { $0.closesAt.map { [steps = $0.steps] in steps >= $0 } ?? false }
        // It's an honest server
        #expect(outcome.lostByServer.isEmpty, "\(run.withLock { $0.log })")
        if !wasClosed { #expect(outcome.stop == nil && outcome.failure == nil, "\(run.withLock { $0.log })") }
    }

    private static func settle(_ who: Int, on device: SealedDevice, in run: OSAllocatedUnfairLock<Run>) async throws {
        guard try device.conflict(id) != nil else { return }
        let strategy = run.withLock { run in
            let strategy = [ConflictResolutionStrategy.keepLocal, .keepServer, .keepBoth].randomElement(using: &run.random)!
            run.log.append("\(run.users[who].name) settles: \(strategy)")
            return strategy
        }
        _ = try await device.service.resolveConflict(noteId: id, strategy: strategy)
    }

    /// Everything of a note's text on one device, wherever it is, copies made to keep both included.
    private static func texts(on device: SealedDevice) throws -> Set<String> {
        var texts = Set<String>()
        for note in try device.read({ try NoteRecord.fetchAll($0) }) { texts.insert(try ChangeVault.opened(note.content)) }
        for version in try device.read({ try NoteVersionRecord.fetchAll($0) }) { texts.insert(try ChangeVault.opened(version.content)) }
        if let conflict = try device.conflict(id) { texts.insert(conflict.serverContent) }
        return texts
    }

    /// Nil if all is well.
    private static func problem(ofSeed seed: UInt64) async throws -> String? {
        let first = try SealedDevice()
        _ = try first.notes.create(id: id, content: "first", tags: [], key: key)
        try await first.synced()
        let devices = [first, try first.another(), try first.another()]
        for device in devices.dropFirst() { try await device.synced() }
        let run = OSAllocatedUnfairLock(initialState: Run(
            random: Seeded(state: seed), users: zip(["A", "B", "C"], devices).map { User(name: $0, device: $1) }
        ))
        for _ in 0..<10 {
            let who = try run.withLock { run in
                let who = Int.random(in: 0..<3, using: &run.random)
                for _ in 0..<Int.random(in: 0..<3, using: &run.random) {
                    try run.act(Act.allCases.randomElement(using: &run.random)!, by: who)
                }
                return who
            }
            if run.withLock({ Bool.random(using: &$0.random) }) { try await settle(who, on: devices[who].reopened(), in: run) }
            try await sync(who, in: run)
        }

        for _ in 0..<3 {
            for device in devices {
                let outcome = try await device.reopened().syncing()
                if outcome.stop != nil || outcome.failure != nil || !outcome.unverified.isEmpty || !outcome.heldBack.isEmpty {
                    return "it doesn't end: \(outcome) \(run.withLock { $0.log })"
                }
            }
        }
        let log = run.withLock { $0.log }.joined(separator: ", ")
        let head = try #require(first.server.held("note", id, in: first.account))
        for user in run.withLock({ $0.users }) {
            let device = user.device
            if try await device.pushed({ try await device.reopened().syncing() }) != [] { return "\(user.name) still pushes: \(log)" }
            if let last = user.last, try !texts(on: device).contains(last) { return "\(last) is lost on \(user.name): \(log)" }
            guard let note = try device.stored(id) else {
                if !head.gone { return "gone on \(user.name), and not on the server: \(log)" }
                continue
            }
            let token = try #require(note.contentHash)
            if let conflict = try device.conflict(id) {
                let theirs = try conflict.serverContentHash.map { try device.items.keys.revisionId(.note, id: id, token: $0) }
                if theirs != head.rev { return "\(user.name) is asked about something old: \(log)" }
            } else if try device.items.keys.revisionId(.note, id: id, token: token) != head.rev || note.needsSync {
                return "\(user.name) isn't in step: \(log)"
            } else if try !head.gone && device.textOnServer(id) != device.text(id) {
                return "\(user.name) has another text under the same token: \(log)"
            } else if head.gone != note.deletedElsewhere {
                return "\(user.name) doesn't know that it's deleted: \(log)"
            } else if try !run.withLock({ $0.hasPurged }) && SyncService.decodeAttachments(note.attachments)
                .contains(where: { try device.fileText($0) == nil }) {
                return "\(user.name) lacks a file: \(log)"
            }
        }
        return nil
    }

    @Test func nothingIsLostWhateverHappens() async throws {
        let bounds = ProcessInfo.processInfo.environment["RANDOM_SEEDS"]?.split(separator: "-").compactMap { UInt64($0) }
        let seeds = bounds.map { $0[0]...$0[1] } ?? 1...60
        try await withThrowingTaskGroup(of: Void.self) { group in
            for (index, seed) in seeds.enumerated() {
                if index >= 6 { try await group.next() }
                group.addTask {
                    let problem = try await Self.problem(ofSeed: seed)
                    #expect(problem == nil, "seed \(seed): \(problem ?? "")")
                }
            }
            try await group.waitForAll()
        }
    }
}
