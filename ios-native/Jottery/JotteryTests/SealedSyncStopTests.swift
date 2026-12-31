import CryptoKit
import Foundation
import GRDB
import os
import Testing

@testable import Jottery

/// The app can be closed between any two steps of a sync, and the user can do something between
/// any two. These run one sync of everything at once, again and again, each time with that at
/// another step, and compare what comes of it with a sync that nothing disturbed. The steps are
/// counted, not listed: every request, before it arrives and after its answer has left, and every
/// transaction, before and after.
@Suite(.lettingGo) struct SealedSyncStopTests {
    private static let key = SealedDevice.key

    // MARK: - Two devices with something of every kind

    /// What each item is for says its name. The ids are the same at every run.
    private enum Name: String, CaseIterable {
        case editedHere, editedThere, editedByBoth, deletedHere, deletedThere, deletedByBoth
        case editedHereDeletedThere, deletedHereEditedThere, binnedHereDeletedThere, binnedHereEditedThere, restoredHere
        case pinnedHere, withLostFile, newHere, newThere, withOwnVersion

        var id: String {
            let place = Name.allCases.firstIndex(of: self)!
            return "00000000-0000-4000-8000-0000000000\(place < 10 ? "0" : "")\(place)"
        }
    }

    private struct Pair: Sendable {
        let device, other: SealedDevice
        let searches: [String: String]
        /// Every text that a user has typed.
        let texts: Set<String>
    }

    private static func pair() async throws -> Pair {
        let device = try SealedDevice()
        func note(_ name: Name, on device: SealedDevice, files: [AttachmentRef] = []) throws {
            _ = try device.notes.create(id: name.id, content: "\(name) first", tags: ["tag"], attachments: files, key: key)
        }
        let isThere: Set<Name> = Set(Name.allCases).subtracting([.newHere, .newThere, .withLostFile])
        for name in Name.allCases where isThere.contains(name) { try note(name, on: device) }
        let lost = try device.file("lost")
        try note(.withLostFile, on: device, files: [lost])
        var searches: [String: String] = [:]
        for name in ["hereOnly", "thereOnly", "both", "deletedHere", "deletedThere"] { searches[name] = try device.search("\(name) first") }
        try await device.synced()
        let other = try device.another()
        try await other.synced()

        func edit(_ name: Name, on device: SealedDevice, _ whose: String) throws { try device.edit(name.id, "\(name) \(whose)") }
        func edit(_ search: String, on device: SealedDevice, at date: String) throws {
            let name = try ChangeVault.sealed("\(search) \(date)")
            try device.write { db in
                try device.searches.recordChange(id: searches[search]!, key: key, at: date, in: db) { $0.name = name }
            }
        }
        func version(_ text: String, on device: SealedDevice) throws {
            var version = NoteVersionRecord.from(try #require(try device.stored(Name.withOwnVersion.id)), reason: "sync")
            (version.versionKey, version.content, version.contentHash) = ("\(version.noteId):9", try ChangeVault.sealed(text), SyncKeys.newToken())
            try device.write { [version] in try version.insert($0) }
        }

        // First one deletion that has got through, and is undone here
        try other.notes.permanentlyDelete(id: Name.restoredHere.id, key: key)
        try await other.synced()
        try await device.synced()

        for name in [Name.editedThere, .editedByBoth, .deletedHereEditedThere, .binnedHereEditedThere] { try edit(name, on: other, "theirs") }
        for name in [Name.deletedThere, .deletedByBoth, .editedHereDeletedThere, .binnedHereDeletedThere] {
            try other.notes.permanentlyDelete(id: name.id, key: key)
        }
        try note(.newThere, on: other, files: [try other.file("theirs")])
        try version("version theirs", on: other)
        try edit("thereOnly", on: other, at: "2026-07-01T00:00:00.000Z")
        try edit("both", on: other, at: "2026-07-02T00:00:00.000Z")
        _ = try other.searches.delete(id: searches["deletedThere"]!, key: key)
        try await other.synced()

        for name in [Name.editedHere, .editedByBoth, .editedHereDeletedThere, .withLostFile] { try edit(name, on: device, "mine") }
        for name in [Name.deletedHere, .deletedByBoth, .deletedHereEditedThere] { try device.notes.permanentlyDelete(id: name.id, key: key) }
        for name in [Name.binnedHereDeletedThere, .binnedHereEditedThere] { try device.notes.softDelete(id: name.id, key: key) }
        try device.notes.restore(id: Name.restoredHere.id, key: key)
        try device.notes.togglePin(id: Name.pinnedHere.id, key: key)
        try note(.newHere, on: device, files: [try device.file("mine")])
        try version("version mine", on: device)
        try edit("hereOnly", on: device, at: "2026-07-01T00:00:00.000Z")
        try edit("both", on: device, at: "2026-07-03T00:00:00.000Z")
        _ = try device.searches.delete(id: searches["deletedHere"]!, key: key)
        device.server.vault(of: device.account) { $0.blobs[lost.id] = nil }

        let texts = try [device, other].reduce(into: Set<String>()) { texts, device in
            for name in Name.allCases {
                if let text = try device.text(name.id) { texts.insert(text.replacingOccurrences(of: "bin: ", with: "")) }
                texts.formUnion(try device.historyTexts(name.id))
            }
        }
        return Pair(device: device, other: other, searches: searches, texts: texts)
    }

    // MARK: - What came of it

    /// Everything but tokens and dates, which differ from run to run.
    private static func state(of pair: Pair) throws -> [String] {
        var lines: [String] = []
        for (whose, device) in [("device", pair.device), ("other", pair.other)] {
            for name in Name.allCases {
                let note = try device.stored(name.id)
                let flags = note.map { note in
                    [(note.needsSync, "unsent"), (note.pinned, "pinned"), (note.deletedElsewhere, "deletedElsewhere"), (note.onlyBinned, "onlyBinned")]
                        .filter(\.0).map(\.1)
                } ?? []
                let files = try note.map { try SyncService.decodeAttachments($0.attachments).map { try device.fileText($0) ?? "lacking" } } ?? []
                lines.append("\(whose) \(name): \(try device.text(name.id) ?? "none") \(flags) \(files)")
                lines.append("\(whose) \(name) history: \(try device.history(name.id).map { "\(try ChangeVault.opened($0.content))\($0.sent ? "" : " unsent")" }.sorted())")
                if let conflict = try device.conflict(name.id) {
                    lines.append("\(whose) \(name) conflict: \(conflict.serverContent), before \(conflict.ancestor?.content ?? "?")")
                }
                if let deletion = try device.deletion(name.id) { lines.append("\(whose) \(name) deletion: \(deletion.sent ? "sent" : "unsent")") }
            }
            for (name, id) in pair.searches.sorted(by: { $0.key < $1.key }) {
                let isUnsent = try device.storedSearch(id)?.needsSync == true
                lines.append("\(whose) search \(name): \(try device.searchName(id) ?? "none")\(isUnsent ? " unsent" : "")")
            }
            lines += try device.sync.unverifiedItems().map { "\(whose) unverified \($0.kind) \($0.id) \($0.reason)" }
            lines += try device.sync.heldBackItems().map { "\(whose) held back \($0.kind) \($0.id) \($0.reason)" }
        }
        let vault = pair.device.server.vault(of: pair.device.account)
        lines += try vault.items.values.map(\.item).map { item in
            switch try item.sealed.open(with: pair.device.items.keys) {
            case .note(let body): "server \(body.id): \(body.deleted ? "bin: " : "")\(body.content) \(body.pinned)"
            case .version(let body): "server version of \(body.noteId): \(body.content)"
            case .search(let body): "server search: \(body.deleted ? "bin: " : "")\(body.name)"
            case .deletion: "server \(item.id): deleted"
            case nil: "?"
            }
        }.sorted()
        lines.append("server files: \(vault.blobs.count)")
        return lines
    }

    // MARK: - Steps

    private struct Closed: Error {}

    /// Counts the steps of a sync, and does something at one of them.
    private final class Steps: Sendable {
        private let count = OSAllocatedUnfairLock(initialState: 0)
        var passed: Int { count.withLock { $0 } }
        let chosen: Int
        let act: @Sendable () -> Void
        init(at chosen: Int, _ act: @escaping @Sendable () -> Void) { (self.chosen, self.act) = (chosen, act) }

        /// Returns whether it was the chosen one, or is after it.
        func pass() -> Bool {
            let place = count.withLock { defer { $0 += 1 }; return $0 }
            if place == chosen { act() }
            return place >= chosen
        }
    }

    /// Nothing gets through from the chosen step on, in either direction: the app is gone.
    private static func close(_ device: SealedDevice, at step: Int) -> Steps {
        let steps = Steps(at: step) {}
        device.server.change { state in
            state.before = { $0.apiKey == device.account.apiKey && steps.pass() ? .failure(.networkConnectionLost) : nil }
            state.after = { request, _ in request.apiKey == device.account.apiKey && steps.pass() ? .failure(.networkConnectionLost) : nil }
        }
        device.around.state.withLock { $0.passes = { _ in if steps.pass() { throw Closed() } } }
        return steps
    }

    private static func undisturb(_ device: SealedDevice) {
        device.server.change { ($0.before, $0.after) = ({ _ in nil }, { _, _ in nil }) }
        device.around.state.withLock { $0.passes = { _ in } }
    }

    private static func finish(_ pair: Pair) async throws {
        for _ in 0..<2 {
            try await pair.device.reopened().synced()
            try await pair.other.synced()
        }
    }

    /// Runs `test` for every step of the sync, a few at a time.
    private static func atEveryStep(_ test: @escaping @Sendable (Int) async throws -> Void) async throws {
        let whole = try await pair()
        let steps = close(whole.device, at: .max)
        try await whole.device.synced()
        let count = steps.passed
        #expect(count > 40)
        try await withThrowingTaskGroup(of: Void.self) { group in
            for step in 0..<count {
                if step >= 6 { try await group.next() }
                group.addTask { try await test(step) }
            }
            try await group.waitForAll()
        }
    }

    // MARK: - Tests

    /// Closed at any step and opened again, it all ends as if it hadn't been.
    @Test func closedAtAnyStep() async throws {
        let whole = try await Self.pair()
        try await whole.device.synced()
        try await Self.finish(whole)
        let expected = try Self.state(of: whole)
        #expect(!expected.contains { $0.contains("lacking") || $0.contains("held back") || $0.contains("unverified") })

        try await Self.atEveryStep { step in
            let pair = try await Self.pair()
            _ = Self.close(pair.device, at: step)
            try await pair.device.syncing()
            Self.undisturb(pair.device)
            try await Self.finish(pair)
            let state = try Self.state(of: pair)
            #expect(state == expected, "closed at \(step): \(state.difference(from: expected).map { "\($0)" }.joined(separator: "\n"))")
        }
    }

    enum Midway: String, CaseIterable, Sendable { case page, fileThatComes, fileThatGoes }

    /// The app's time in the background is over, or it locks, while a page or a file is on its way.
    /// What came before is kept, nothing is half stored, and the next service goes on from there.
    @Test(arguments: Midway.allCases)
    func timeRunsOutMidway(_ midway: Midway) async throws {
        let first = try SealedDevice()
        let theirs = try first.file("theirs")
        try first.note("with a file", files: [theirs])
        for number in 0..<150 { try first.search("search \(number)") }
        try await first.synced()
        let device = try first.another()
        let mine = try device.file("mine")
        let id = try device.note("of this device", files: [mine])

        let pages = OSAllocatedCounter()
        device.server.change { $0.before = { [service = device.service] request in
            let isIt = switch midway {
            case .page: request.name == "v2/sync/pull" && pages.next() == 1
            case .fileThatComes: request.method == "GET" && request.name == "v2/blobs"
            case .fileThatGoes: request.method == "PUT"
            }
            guard isIt else { return nil }
            Task { await service.stop() }
            return .never
        } }
        #expect(try await device.syncing().stop == .locked)
        let searches = try device.searches.listAll(key: Self.key).count
        #expect(midway == .page ? (50...100).contains(searches) : searches == (midway == .fileThatGoes ? 0 : 150))
        #expect(try device.files.listBlobIds() == [mine.data])
        // A service that was stopped does nothing more
        let count = device.server.requests.count
        _ = try? await device.service.sync()
        #expect(device.server.requests.count == count)

        Self.undisturb(device)
        let next = device.reopened()
        let requests = try await next.requests { try await next.synced() }
        #expect(try next.searches.listAll(key: Self.key).count == 150)
        #expect(try next.fileText(theirs) == "theirs" && next.textOnServer(id) == "of this device")
        #expect(device.server.vault(of: device.account).blobs.count == 2)
        // From the page after the last one that was stored
        #expect(requests.count { $0 == "v2/sync/pull" } == (midway == .fileThatGoes ? 2 : 1))
    }

    private struct Doing: Sendable, CustomTestStringConvertible {
        let testDescription: String
        /// What the note says afterwards. Nil if it's gone.
        let text: String?
        let act: @Sendable (SealedDevice, String) throws -> Void

        static let all = [
            Doing(testDescription: "typing", text: "typed meanwhile") { try $0.edit($1, "typed meanwhile") },
            Doing(testDescription: "deleting", text: nil) { try $0.notes.permanentlyDelete(id: $1, key: key) },
        ]
    }

    /// Whatever the user does at any step is there in the end, on both devices, or asked about; and
    /// no text that anyone has typed is lost.
    @Test(arguments: [0, 1], [Name.editedHere, .editedThere, .editedHereDeletedThere].map(\.rawValue))
    func atWorkAtAnyStep(_ which: Int, _ rawName: String) async throws {
        let (doing, name) = (Doing.all[which], Name(rawValue: rawName)!)
        try await Self.atEveryStep { step in
            let pair = try await Self.pair()
            let device = pair.device
            let steps = Steps(at: step) { try? doing.act(device, name.id) }
            device.server.change { state in
                state.before = { if $0.apiKey == device.account.apiKey { _ = steps.pass() }; return nil }
                state.after = { request, _ in if request.apiKey == device.account.apiKey { _ = steps.pass() }; return nil }
            }
            device.around.state.withLock { $0.passes = { _ in _ = steps.pass() } }
            let outcome = try await device.syncing()
            #expect(outcome.stop == nil && outcome.failure == nil, "\(doing.testDescription) at \(step)")
            Self.undisturb(device)
            try await Self.finish(pair)

            let (mine, theirs, conflict) = (try device.text(name.id), try pair.other.text(name.id), try device.conflict(name.id))
            // Deleting a note doesn't delete a text that this device hadn't seen yet
            let isUnseen = doing.text == nil && name == .editedThere && mine == "editedThere theirs"
            #expect(mine == doing.text || isUnseen, "\(doing.testDescription) at \(step): \(mine ?? "none")")
            if conflict == nil {
                #expect(theirs == mine || theirs?.hasPrefix("bin: ") == true && mine == nil, "\(doing.testDescription) at \(step): \(theirs ?? "none")")
                #expect(try device.stored(name.id)?.needsSync != true, "\(doing.testDescription) at \(step)")
            }
            guard doing.text != nil else { return }
            var found = Set<String>()
            for each in [device, pair.other] {
                found.formUnion(try each.historyTexts(name.id))
                if let text = try each.text(name.id) { found.insert(text) }
                if let conflict = try each.conflict(name.id) { found.insert(conflict.serverContent) }
            }
            // Not what the user typed over before it had gone anywhere
            for text in pair.texts where text.hasPrefix("\(name) ") && !text.hasSuffix(" mine") {
                #expect(found.contains(text), "\(text) is lost, \(doing.testDescription) at \(step)")
            }
        }
    }
}
