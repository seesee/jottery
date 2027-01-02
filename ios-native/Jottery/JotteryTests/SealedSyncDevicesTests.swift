import Foundation
import GRDB
import os
import Testing

@testable import Jottery

/// Two and three devices of one account at random: every change that the app offers, several notes
/// at once, with syncs that lose their connection, are closed, or have somebody at work in the middle.
/// In the end all have the same, and no text is lost.
///
/// In half of the kinds they begin with version 1. The account moves at some point, by another device or by one of these,
/// and each device joins at another. In the last kind, one of them gives a sealed account another key.
///
/// `RANDOM_SEEDS=from-to` runs others than the usual ones (`TEST_RUNNER_RANDOM_SEEDS` for
/// xcodebuild), `RANDOM_LIFE=upgraded` only that kind, and `RANDOM_TIMES=48` each so often. One that fails says what was done, in order.
struct SealedSyncDevicesTests {
    private typealias Trouble = Household.Trouble

    /// Without the numbers in a note's history: each device counts for itself, a backup gives a number
    /// that two versions share to one of them, and neither is a change. `isFromBefore`: under version 1, each
    /// device also noted for itself when, why and on top of what it made a version, and wrote one date in two ways.
    private static func comparable(_ all: [String: SealedBody], isFromBefore: Bool) -> [String: SealedBody] {
        all.compactMapValues { body in
            switch body {
            case .note(var note):
                note.version = 0
                if isFromBefore {
                    (note.createdAt, note.modifiedAt) = (asOne(note.createdAt), asOne(note.modifiedAt))
                    (note.archivedAt, note.lockedAt, note.deletedAt) = (note.archivedAt.map(asOne), note.lockedAt.map(asOne), note.deletedAt.map(asOne))
                }
                return .note(note)
            case .version(var version):
                version.version = 0
                if isFromBefore { (version.createdAt, version.syncedAt, version.reason, version.parentHash) = ("", "", "", nil) }
                return .version(version)
            case .search(var search):
                if isFromBefore { (search.createdAt, search.modifiedAt) = (asOne(search.createdAt), asOne(search.modifiedAt)) }
                return .search(search)
            case .deletion: return nil
            }
        }
    }

    private static func asOne(_ date: String) -> String { Date(iso8601: date)?.iso8601 ?? date }

    private static func check(_ isFine: Bool, _ what: @autoclosure () -> String) throws {
        if !isFine { throw Trouble(what()) }
    }

    private static func run(_ seed: UInt64, in home: Household) async throws {
        try await home.liveOn(steps: 20 + Int(seed % 20))
        try await home.settleDown()

        /// What the one lacks that the other has. The history of a note that is back is another matter: the
        /// server threw it away with the note, and so did the device that deleted it. That one gets the
        /// versions that are new, and the others when it pulls everything. A third one can't tell that the
        /// server hasn't got those any more that it had once, and keeps them to itself.
        func lacking(_ one: [String: SealedBody], _ other: [String: SealedBody], isStrict: Bool = false) -> [String] {
            other.filter { name, body in
                guard one[name] == nil else { return false }
                if !isStrict, case .version(let version) = body, home.deleted.contains(version.noteId) { return false }
                return true
            }.map(\.key).sorted()
        }
        var returned = 0
        for member in home.members {
            let (here, there) = (comparable(try home.bodies(member), isFromBefore: home.isFromBefore),
                                 comparable(try home.onServer(), isFromBefore: home.isFromBefore))
            try check(lacking(here, there).isEmpty, "\(member.name) lacks at once: \(lacking(here, there))")
            returned += lacking(here, there, isStrict: true).count
        }
        if returned > 0 {
            Household.count("allowed: versions of a note that is back, lacking for a month", returned)
            try await home.aMonthLater()
        }

        let everything = try home.onServer()
        let server = comparable(everything, isFromBefore: home.isFromBefore)
        for member in home.members {
            let name = member.name
            let all = try home.bodies(member)
            for (item, body) in all {
                guard case .deletion = body else { continue }
                guard case .deletion? = everything[item] else { throw Trouble("\(name) holds \(item) for a deletion that isn't") }
            }
            var here = comparable(all, isFromBefore: home.isFromBefore)
            try check(lacking(here, server, isStrict: true).isEmpty, "\(name) lacks \(lacking(here, server, isStrict: true))")
            try check(lacking(server, here).isEmpty, "only \(name) has \(lacking(server, here))")
            let onlyHere = lacking(server, here, isStrict: true)
            if !onlyHere.isEmpty { Household.count("allowed: versions of a note that is back, which only one device has", onlyHere.count) }
            onlyHere.forEach { here[$0] = nil }
            for (item, body) in here {
                guard let there = server[item], there != body else { continue }
                if case .note(let mine) = body, case .note(let theirs) = there, home.isBehindForItsBackup(mine, theirs, on: member) {
                    Household.count("allowed: a full chain that lacks what went up as its backup was made")
                    continue
                }
                throw Trouble("\(name) has \(item) otherwise than the server:\n\(body)\n\(there)")
            }

            let files = try home.files(member)
            let blobs = home.server.vault(of: member.device.account).blobs
            let gone = home.lostFiles.union(home.deletedFiles).subtracting(blobs.keys)
            let absent = files.inNotes.filter { !files.stored.contains($1) && !gone.contains($0) }.keys
            try check(absent.isEmpty, "\(name) lacks files: \(absent)")
            let nowhere = Set(files.inVersions.merging(files.inNotes) { $1 }.filter { !files.stored.contains($1) && blobs[$0] == nil }.keys)
            let unaccounted = nowhere.subtracting(gone)
            let removed = try unaccounted.filter { try home.isOnlyInVersionsMadeAsItWasRemoved($0, on: member) }
            try check(removed == unaccounted, "nobody has files that \(name)'s versions name: \(unaccounted.subtracting(removed))")
            if !removed.isEmpty { Household.count("allowed: files that were removed as their note was being sent", removed.count) }
            let deleted = nowhere.intersection(home.deletedFiles)
            if !deleted.isEmpty { Household.count("allowed: files that were deleted with their note before they had gone up", deleted.count) }
            // Of one from before, nobody knows whether the server has it until it's sent or fetched, and the sync only
            // removes those that the server has. So these stay for good, and cost their room. Nothing names them
            let strays = member.strays.subtracting(try member.device.read { try String.fetchAll($0, sql: "SELECT id FROM attachments WHERE uploaded = 1") })
            let unneeded = files.stored.subtracting(files.inNotes.values).subtracting(files.inVersions.values)
            let unnamed = unneeded.subtracting(strays)
            if unnamed.count < unneeded.count { Household.count("allowed: files from before joining that nothing names", unneeded.count - unnamed.count) }
            try check(unnamed.isEmpty, "\(name) keeps files for nothing: \(unnamed)")

            let before = try home.dump(member)
            var outcome: SealedSyncOutcome?
            let requests = try await member.device.requests { outcome = try await member.device.syncing() }
            try check(requests == ["v2/vault", "v2/sync/pull"], "\(name) has more to send: \(requests)")
            let told = Set((outcome?.lackingFiles ?? [:]).values.flatMap(\.self))
            // Of one in the bin too, as it can be restored
            let named = Set(files.inNotes.merging(files.held) { $1 }.filter { !files.stored.contains($1) }.keys)
            try check(told == gone.intersection(named), "\(name) is told that it lacks files: \(told)")
            let lost = told.subtracting(home.deletedFiles)
            if !lost.isEmpty { Household.count("allowed: files that went with a lost device before they had gone up", lost.count) }
            let after = try home.dump(member)
            for (table, rows) in before where after[table] != rows { throw Trouble("\(name) has more to store in \(table)") }
        }
        let back = try home.cameBackForNothing()
        try check(back.isEmpty, "deleted for good, and back: \(back)")
        let lost = try home.lostTexts()
        try check(lost.isEmpty, "texts that are nowhere: \(lost)")
    }

    /// Nil if all is well.
    private static func problem(ofSeed seed: UInt64, _ life: Household.Life) async -> String? {
        var home: Household?
        defer { home?.close() }
        do {
            let made = try Household(seed: seed, count: seed % 2 == 0 ? 3 : 2, life: life)
            home = made
            try await run(seed, in: made)
            guard !made.overlaps.isEmpty else { return nil }
            return await "two things at once: \(made.overlaps)\n\(made.story())"
        } catch {
            let overlaps = home?.overlaps ?? []
            return await "\(overlaps.isEmpty ? "" : "two things at once: \(overlaps)\n")\(error)\n\(home?.story() ?? "")"
        }
    }

    /// Or a life goes on beside the hook of a move that was stopped, and what it says of lost texts is worth nothing.
    @Test("Whoever waits for the server waits for the answers too that nobody wants any more")
    func anAnswerThatIsGivenUpIsWaitedFor() async throws {
        let (begins, hasBegun) = AsyncStream<Void>.makeStream()
        let (isGivenUp, isDone) = (DispatchSemaphore(value: 0), OSAllocatedUnfairLock(initialState: false))
        let server = FakeSealedServer()
        server.change {
            $0.before = { _ in
                hasBegun.yield()
                isGivenUp.wait()
                isDone.withLock { $0 = true }
                return nil
            }
        }
        let client = SealedClient(endpoint: server.endpoint, apiKey: server.account().apiKey, configuration: server.configuration)
        let asking = Task { try? await client.vault() }
        for await _ in begins { break }
        asking.cancel()
        #expect(await asking.value == nil && !isDone.withLock { $0 })
        isGivenUp.signal()
        await server.hasAnswered()
        #expect(isDone.withLock { $0 })
    }

    /// The only thing that runs here by a clock is the other request, whose end says that the time is up.
    @Test("On a slow machine nobody is given up on as the person types, as a life would then go on beside the typing", arguments: [true, false])
    func aSlowAnswerIsWaitedFor(hasOwnLimit: Bool) async throws {
        let isTimeUp = DispatchSemaphore(value: 0)
        let server = ScriptedServer { _, _ in
            isTimeUp.wait()
            return .status(200)
        }
        func ask(_ host: String, _ configuration: URLSessionConfiguration) async -> URLError.Code? {
            configuration.timeoutIntervalForRequest = hasOwnLimit ? 120 : 0.1
            var request = URLRequest(url: URL(string: "https://\(host)/api/v2/vault")!)
            if hasOwnLimit { request.timeoutInterval = 0.1 }
            do { _ = try await URLSession(configuration: configuration).data(for: request) } catch { return (error as? URLError)?.code }
            return nil
        }
        async let answer = ask(server.host, server.configuration)
        for await _ in server.events { break }
        let silent = URLSessionConfiguration.ephemeral
        silent.protocolClasses = [SilentTransport.self]
        #expect(await ask("silent.example", silent) == .timedOut)
        isTimeUp.signal()
        #expect(await answer == nil)
    }

    @Test(arguments: Household.Life.allCases) func everyDeviceEndsWithTheSameAndNoTextIsLost(_ life: Household.Life) async throws {
        let environment = ProcessInfo.processInfo.environment
        let bounds = environment["RANDOM_SEEDS"]?.split(separator: "-").compactMap { UInt64($0) }
        var seeds = Array(bounds.map { $0[0]...$0[1] } ?? 1...8) // about a second for each kind
        if let only = environment["RANDOM_LIFE"], !only.isEmpty, only != "\(life)" { return }
        // One life many times over shows what depends on the machine
        if let times = environment["RANDOM_TIMES"].flatMap(Int.init) { seeds = seeds.flatMap { Array(repeating: $0, count: times) } }
        await withTaskGroup(of: Void.self) { group in
            for (index, seed) in seeds.enumerated() {
                if index >= 8 { await group.next() }
                group.addTask {
                    if let problem = await Self.problem(ofSeed: seed, life) { Issue.record("\(life), seed \(seed): \(problem)") }
                }
            }
        }
        if bounds != nil { print("Done: \(Household.done.withLock { $0 }.sorted { $0.key < $1.key }.map { "\($0.key): \($0.value)" })") }
    }
}

/// Never answers, and leaves a request the limit that it has.
private final class SilentTransport: URLProtocol, @unchecked Sendable {
    override class func canInit(with request: URLRequest) -> Bool { true }
    override class func canonicalRequest(for request: URLRequest) -> URLRequest { request }
    override func startLoading() {}
    override func stopLoading() {}
}
