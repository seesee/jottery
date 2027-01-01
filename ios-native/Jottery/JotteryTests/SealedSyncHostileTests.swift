import CryptoKit
import Foundation
import GRDB
import os
import Testing

@testable import Jottery

/// A sealed sync with a server that lies, in one way at a time, always to the same vault. After
/// each nothing is lost, nothing goes up that nobody wrote, the sync has ended by itself and says
/// what it couldn't verify, and only that. Then the server turns honest, and both sides come to
/// where they would have been.
@Suite(.lettingGo) struct SealedSyncHostileTests {
    typealias Request = FakeSealedServer.Request
    typealias Reply = FakeSealedServer.Reply
    typealias Name = HostileVault.Name

    // MARK: - Cases

    /// When both sides are again what they would have been with an honest server, at the latest.
    enum Mends: Sendable {
        /// Within two syncs.
        case byItself
        /// Once everything is pulled again: when the user has it done, as they are told that
        /// something is wrong, or within a month.
        case inAFullPull
        /// The same after a day, once the items that were called bad are sent again.
        case aDayLater
        /// Not before what the server said that it took is changed again. Nobody can tell.
        case onceEdited
        /// Not by any sync, as the server is behind what it said before: the user has to decide. Nothing is
        /// lost, and all is as it was if that had never been said.
        case neverBySyncing
    }

    struct Case: CustomTestStringConvertible, Sendable {
        let testDescription: String
        var turn: @Sendable (HostileVault) -> Void
        /// Each as "kind id reason".
        var unverified: @Sendable (HostileVault) -> Set<String> = { _ in [] }
        /// Each as "kind id".
        var heldBack: @Sendable (HostileVault) -> Set<String> = { _ in [] }
        var stop: SealedSyncStop?
        var nameless = 0
        var mends = Mends.byItself
        /// What stays another way than with an honest server, for good.
        var remains: @Sendable (HostileVault, inout HostileVault.End) -> Void = { _, _ in }

        init(_ name: String, _ turn: @escaping @Sendable (HostileVault) -> Void) { (testDescription, self.turn) = (name, turn) }

        func with(_ change: (inout Case) -> Void) -> Case {
            var changed = self
            change(&changed)
            return changed
        }
        func unverified(_ names: @escaping @Sendable (HostileVault) -> Set<String>, _ mends: Mends = .inAFullPull) -> Case {
            with { ($0.unverified, $0.mends) = (names, mends) }
        }
        func holdsBack(_ names: @escaping @Sendable (HostileVault) -> Set<String>) -> Case {
            with { ($0.heldBack, $0.mends) = (names, .aDayLater) }
        }
        func stops(_ stop: SealedSyncStop) -> Case { with { $0.stop = stop } }
        func mends(_ mends: Mends) -> Case { with { $0.mends = mends } }
        func remains(_ change: @escaping @Sendable (HostileVault, inout HostileVault.End) -> Void) -> Case {
            with { $0.remains = change }
        }
    }

    /// What both sides have in the end if the server was honest all along.
    private static let honestEnd = Task {
        let vault = try await HostileVault()
        let outcome = try await vault.mine.synced()
        #expect(outcome.unverified.isEmpty && outcome.heldBack.isEmpty && outcome.lostByServer.isEmpty && outcome.nameless == 0)
        #expect(outcome.conflictNoteIds.isEmpty && outcome.lackingFiles.isEmpty)
        try vault.expectNothingLost()
        try vault.expectOnlyWrittenSent()
        try await vault.mine.synced()
        let end = try vault.end()
        #expect(end.unsent == [Name.conflict.id] && end.setAside.isEmpty)
        #expect(end.here.notes[Name.typing.id]?.content == HostileVault.marked("typed and not saved"))
        #expect(end.here.files == ["here": HostileVault.marked("here"), "fresh": HostileVault.marked("fresh"),
                                   "awaited": HostileVault.marked("awaited")])
        return end
    }

    private static func play(_ one: Case) async throws {
        let honestEnd = try await honestEnd.value
        let vault = try await HostileVault()
        let logged = OSAllocatedUnfairLock(initialState: [String]())
        one.turn(vault)
        let outcome = try await Log.$listener.withValue({ line in logged.withLock { $0.append(line) } }) {
            try await vault.mine.syncing()
        }
        #expect(outcome.stop == one.stop && outcome.failure == nil)
        #expect(Set(outcome.unverified.map { "\($0.kind) \($0.id) \($0.reason)" }) == one.unverified(vault))
        #expect(Set(outcome.heldBack.map { "\($0.kind) \($0.id)" }) == one.heldBack(vault))
        #expect(outcome.nameless == one.nameless)
        #expect(outcome.lostByServer.isEmpty && outcome.conflictNoteIds.isEmpty)
        #expect(vault.requests.count < 300)
        try vault.expectNothingLost()
        try vault.expectNoSecretOut(outcome, logged: logged.withLock { $0 })

        turnHonest(vault)
        if one.mends == .neverBySyncing {
            for _ in 0..<2 { #expect(try await vault.mine.syncing().stop == .lowerGeneration) }
            try vault.expectNothingLost()
            try vault.mine.write { try $0.execute(sql: "DELETE FROM sealed_accounts") }
        }
        func syncTwice() async throws -> HostileVault.End {
            for _ in 0..<2 {
                // The one before has let go of the lock
                let before = vault.requests.count
                try await vault.mine.synced()
                #expect(vault.requests.count > before)
            }
            return try vault.end()
        }
        var end = try await syncTwice()
        if ![.byItself, .neverBySyncing].contains(one.mends) {
            #expect(end != honestEnd, "it mends sooner")
            switch one.mends {
            case .byItself, .neverBySyncing: break
            case .inAFullPull: vault.mine.clock.pass(days: 31)
            case .aDayLater: vault.mine.clock.pass(days: 1.1)
            case .onceEdited:
                vault.mine.clock.pass(days: 31)
                try changeEverything(vault)
            }
            end = try await syncTwice()
        }
        try vault.expectNothingLost()
        try vault.expectOnlyWrittenSent()
        var expected = honestEnd
        one.remains(vault, &expected)
        if one.mends == .onceEdited {
            // The edits put a state into history that has another one after it by now
            for look in [\HostileVault.End.versions, \.versionsThere] {
                end[keyPath: look] = end[keyPath: look].mapValues { _ in 1 }
                expected[keyPath: look] = expected[keyPath: look].mapValues { _ in 1 }
            }
        }
        expectSame(end, expected)
    }

    private static func turnHonest(_ vault: HostileVault) {
        vault.server.change { state in
            (state.before, state.after) = ({ _ in nil }, { _, _ in nil })
            (state.isBad, state.isSkipped, state.isFull) = ({ _ in false }, { _ in false }, false)
        }
    }

    /// Taking each change back at once leaves everything as it was, but for its token.
    private static func changeEverything(_ vault: HostileVault) throws {
        let (mine, key) = (vault.mine, SealedDevice.key)
        for id in try VaultLook(mine).notes.keys where ![Name.conflict.id, Name.held.id].contains(id) {
            for _ in 0..<2 { try mine.notes.togglePin(id: id, key: key) }
        }
        for name in ["other", "search changed"] {
            try mine.searches.update(
                id: vault.search, name: HostileVault.marked(name), query: HostileVault.marked("query"), key: key
            )
        }
    }

    /// Part by part, so that a failure says which.
    private static func expectSame(_ end: HostileVault.End, _ honest: HostileVault.End) {
        #expect(end.here.notes == honest.here.notes)
        #expect(end.here.searches == honest.here.searches)
        #expect(end.here.files == honest.here.files)
        #expect(end.here.deletions == honest.here.deletions)
        #expect(end.here.conflicts == honest.here.conflicts)
        #expect(Set(end.here.ownVersions) == Set(honest.here.ownVersions))
        #expect(end.versions == honest.versions)
        #expect(end.versionsThere == honest.versionsThere)
        #expect(end.there == honest.there)
        #expect(end.filesThere == honest.filesThere)
        #expect(end.unsent == honest.unsent)
        #expect(end.setAside == honest.setAside)
    }

    // MARK: - Ways to lie

    enum Route: CaseIterable, Sendable {
        case vault, push, pull, item, getFile, putFile

        func `is`(_ request: Request) -> Bool {
            switch self {
            case .vault: request.name == "v2/vault"
            case .push: request.name == "v2/sync/push"
            case .pull: request.name == "v2/sync/pull"
            case .item: request.name == "v2/items"
            case .getFile: request.name == "v2/blobs" && request.method == "GET"
            case .putFile: request.name == "v2/blobs" && request.method == "PUT"
            }
        }
    }

    /// Counts how often something is asked for.
    final class Count: Sendable {
        private let value = OSAllocatedUnfairLock(initialState: 0)
        /// From 1.
        @discardableResult
        func next() -> Int { value.withLock { $0 += 1; return $0 } }
        var now: Int { value.withLock { $0 } }
    }

    typealias JSON = [String: JSONValue]

    /// The server does as it should, and what it says is then changed.
    static func changing(_ route: Route, _ change: @escaping @Sendable (inout JSON, Request) -> Void) -> @Sendable (HostileVault) -> Void {
        { vault in changing(vault, route, change) }
    }

    static func changing(_ vault: HostileVault, _ route: Route, _ change: @escaping @Sendable (inout JSON, Request) -> Void) {
        vault.server.change { state in
            state.after = { request, reply in
                guard route.is(request), case .parts(200, let parts, _) = reply,
                      var json = try? JSONDecoder().decode(JSON.self, from: parts[0]) else { return nil }
                change(&json, request)
                return FakeSealedServer.json(json)
            }
        }
    }

    /// Whatever it's asked for, and nothing is stored.
    static func answering(_ route: Route, _ answer: @escaping @Sendable (HostileVault, Request) -> Reply?) -> @Sendable (HostileVault) -> Void {
        { vault in vault.server.change { state in state.before = { route.is($0) ? answer(vault, $0) : nil } } }
    }

    static func json(_ item: WireItem) -> JSONValue {
        try! JSONDecoder().decode(JSONValue.self, from: JSONEncoder().encode(item))
    }

    /// Changes the items of each page.
    static func pages(_ change: @escaping @Sendable (HostileVault, inout [JSONValue]) -> Void) -> @Sendable (HostileVault) -> Void {
        { vault in
            changing(vault, .pull) { page, _ in
                var items = page["items"]!.list
                change(vault, &items)
                page["items"] = .array(items)
            }
        }
    }

    /// The same items with others behind them.
    static func adding(_ items: @escaping @Sendable (HostileVault) -> [WireItem]) -> @Sendable (HostileVault) -> Void {
        pages { vault, all in all += items(vault).map(json) }
    }

    /// One item of the pages, whatever kind it is, with something else in it.
    static func only(_ id: String, _ change: @escaping @Sendable (HostileVault, inout WireItem) -> Void) -> @Sendable (HostileVault, inout [JSONValue]) -> Void {
        { vault, all in
            all = all.map { value in
                guard var item = try? JSONDecoder().decode(WireItem.self, from: JSONEncoder().encode(value)), item.id == id else {
                    return value
                }
                change(vault, &item)
                return json(item)
            }
        }
    }

    static func item(_ item: WireItem, _ change: (inout WireItem) -> Void) -> WireItem {
        var changed = item
        change(&changed)
        return changed
    }

    // MARK: - What it gives

    static let swaps: [Case] = [
        Case("the contents of two notes, swapped", pages { vault, all in
            let (one, two) = (vault.there(.changedThere).data, vault.there(.newThere).data)
            only(Name.changedThere.id) { $1.data = two }(vault, &all)
            only(Name.newThere.id) { $1.data = one }(vault, &all)
        }).unverified { _ in ["note \(Name.changedThere.id) sealed", "note \(Name.newThere.id) sealed"] },
        Case("a note under the id of another", adding { vault in [item(vault.there(.changedThere)) { $0.id = Name.clean.id }] })
            .unverified { _ in ["note \(Name.clean.id) sealed"] },
        Case("a note as a revision that another note has", pages(only(Name.changedThere.id) { $1.rev = $0.there(.newThere).rev }))
            .unverified { _ in ["note \(Name.changedThere.id) sealed"] },
        Case("a note as a search with the same id", adding { vault in [item(vault.there(.changedThere)) { $0.kind = "search" }] })
            .unverified { _ in ["search \(Name.changedThere.id) sealed"] },
        Case("a version as a note, and a note as a version", adding { vault in
            [item(vault.there("version", vault.versionThere)) { ($0.kind, $0.noteId) = ("note", nil) },
             item(vault.there(.changedThere)) { ($0.kind, $0.noteId) = ("version", Name.clean.id) }]
        }).unverified { ["note \($0.versionThere) sealed", "version \(Name.changedThere.id) sealed"] },
        Case("a search as a note with the same id", adding { vault in [item(vault.there("search", vault.searchThere)) { $0.kind = "note" }] })
            .unverified { ["note \($0.searchThere) sealed"] },
        Case("a note as a kind that nobody knows", adding { vault in
            [item(vault.there(.changedThere)) { $0.kind = "folder" },
             item(vault.there(.changedThere)) { ($0.kind, $0.id) = ("folder", UUID().uuidString.lowercased()) }]
        }),
        Case("fields that nobody knows", pages { _, all in
            all = all.map { value in
                guard case .object(var item) = value else { return value }
                (item["content"], item["deleted"], item["locked"]) = (.string("theirs"), .bool(true), .bool(true))
                return .object(item)
            }
        }),
        Case("entries that are no items", pages { _, all in
            all += [.null, .integer(7), .string("text"), .array([]), .object(["id": .string(Name.clean.id)]),
                    .object(["kind": .string("note"), "id": .string(Name.clean.id)])]
        }).unverified { _ in ["note \(Name.clean.id) unreadable"] }.with { $0.nameless = 5 },
    ]

    @Test(arguments: swaps) func aServerThatGivesSomethingElse(_ one: Case) async throws { try await Self.play(one) }

    static let past: [Case] = [
        Case("an older state of a note in step", adding { [$0.old[.clean]!] }),
        Case("an older state of one with an unsent edit, and of one that was binned", adding { [$0.old[.edited]!, $0.old[.binned]!] }),
        Case("an older state of a conflict, and of a note held in the bin", adding { [$0.old[.conflict]!, $0.old[.held]!] }),
        Case("an older state of a search", adding { [$0.oldSearch] }),
        Case("an older state of a note that was deleted here", adding { [$0.old[.deleted]!] }),
        Case("a deletion that was undone since", adding { [$0.undoneDeletion] }),
        Case("everything twice, and then as it was", pages { vault, all in
            all += all + (vault.old.values + [vault.oldSearch, vault.undoneDeletion]).map(json)
        }),
        Case("only what is old", pages { vault, all in
            all = (vault.old.values + [vault.oldSearch, vault.undoneDeletion]).map(json)
        }).mends(.inAFullPull),
        Case("only what is old, as everything is pulled again", { vault in
            vault.mine.clock.pass(days: 31)
            pages { vault, all in all = (vault.old.values + [vault.oldSearch, vault.undoneDeletion]).map(json) }(vault)
        }).mends(.inAFullPull),
    ]

    @Test(arguments: past) func aServerThatGoesBackInTime(_ one: Case) async throws { try await Self.play(one) }

    static let labels: [Case] = [
        Case("notes that follow others, or none", pages { vault, all in
            let revs = [vault.there(.clean).rev, vault.there(.edited).rev]
            only(Name.newThere.id) { $1.ancestors = revs }(vault, &all)
            only(Name.changedThere.id) { $1.ancestors = [] }(vault, &all)
        }),
        Case("notes that are gone, and a deletion that isn't", pages { vault, all in
            for name in [Name.newThere, .changedThere, .awaiting] { only(name.id) { $1.gone = $1.kind == "note" }(vault, &all) }
            all.append(json(item(vault.undoneDeletion) { $0.gone = false }))
        }),
        Case("a version of another note", pages { vault, all in only(vault.versionThere) { $1.noteId = Name.clean.id }(vault, &all) }),
        Case("notes that name other files, or none", pages { vault, all in
            only(Name.newThere.id) { $1.blobs = [$0.here.id, UUID().uuidString] }(vault, &all)
            only(Name.awaiting.id) { $1.blobs = [] }(vault, &all)
        }),
    ]

    @Test(arguments: labels) func aServerThatLiesAboutWhatItCanRead(_ one: Case) async throws { try await Self.play(one) }

    static let withheld: [Case] = [
        Case("all but one change", pages { _, all in
            all.removeAll { if case .object(let item) = $0 { item["id"] == .string(Name.changedThere.id) } else { false } }
        }).mends(.inAFullPull),
        Case("nothing", pages { _, all in all = [] }).mends(.inAFullPull),
        Case("all but a file", answering(.getFile) { _, _ in .status(404) }).mends(.inAFullPull),
        Case("nothing of what it says that it took", answering(.push) { _, request in
            accepted(request.pushed)
        }).mends(.onceEdited).remains { vault, end in
            // The states that went up as versions: the first is only here now, and the others are the notes' own
            for version in [vault.before.versions[vault.unsentVersion], vault.before.notes[Name.edited.id]?.asVersion,
                            vault.before.notes[Name.fresh.id]?.asVersion].compactMap({ $0 }) { end.versionsThere[version] = nil }
        },
        Case("no file that it says that it took", answering(.putFile) { _, _ in .status(200) }),
        Case("its word that a note is there no more, though it is", { vault in
            let isAsked = Count()
            vault.server.change { state in
                state.before = { request in
                    guard Route.item.is(request) else { return nil }
                    isAsked.next()
                    return .status(404)
                }
                state.isSkipped = { isAsked.now == 0 && $0.noteId == Name.history.id }
            }
        }),
        Case("that it passes over a version of a note that it has", { vault in
            vault.server.change { $0.isSkipped = { $0.noteId == Name.history.id } }
        }).unverified({ ["version \($0.unsentVersion) noHead"] }, .byItself),
    ]

    @Test(arguments: withheld) func aServerThatKeepsThingsBack(_ one: Case) async throws { try await Self.play(one) }

    static func accepted(_ items: [WireItem], rejected: [JSONValue] = []) -> Reply {
        FakeSealedServer.json([
            "accepted": JSONValue.array(items.map(named)), "rejected": .array(rejected), "skipped": .array([]),
            "missingBlobs": .array([]),
        ])
    }

    static func named(_ item: WireItem) -> JSONValue {
        .object(["kind": .string(item.kind), "id": .string(item.id), "rev": .string(item.rev)])
    }

    // MARK: - Pages without end or sense

    static func page(_ change: @escaping @Sendable (inout JSON, Request, _ count: Int) -> Void) -> @Sendable (HostileVault) -> Void {
        { vault in
            let count = Count()
            changing(vault, .pull) { page, request in change(&page, request, count.next()) }
        }
    }

    static let nonsense: [Case] = [
        Case("the same page for ever", page { page, request, _ in
            let asked = try! JSONDecoder().decode(FakeSealedServer.PullBody.self, from: request.body)
            (page["hasMore"], page["nextCursor"]) = (true, .string(asked.cursor))
        }),
        Case("pages that go round in a circle", page { page, _, count in (page["hasMore"], page["nextCursor"]) = (true, .string("c\(count % 3)")) }),
        Case("empty pages without end", page { page, _, count in
            (page["hasMore"], page["items"], page["nextCursor"]) = (true, .array([]), .string("c\(count)"))
        }),
        Case("more than it was asked for", page { page, _, _ in page["items"] = .array(Array(repeating: page["items"]!.list[0], count: 101)) }),
        Case("a cursor that is none", page { page, _, _ in page["nextCursor"] = "" }),
        Case("a cursor of the wrong type", page { page, _, _ in page["nextCursor"] = 7 }),
        Case("a huge cursor", page { page, _, _ in page["nextCursor"] = .string(String(repeating: "c", count: 100_000)) }),
        Case("less than nothing that is left", page { page, _, _ in page["remaining"] = -1 }),
        Case("less than nothing in the inbox", page { page, _, _ in page["inboxCount"] = -1 }),
        Case("more left than there can be", page { page, _, _ in page["remaining"] = 1_000_000_000_000 }),
        Case("a count that is no number", page { page, _, _ in page["inboxCount"] = "none" }),
        Case("no list", page { page, _, _ in page["items"] = nil }),
    ].map { $0.stops(.unreadableReply) } + [
        Case("nothing left, and still more", page { page, _, count in
            (page["remaining"], page["hasMore"], page["nextCursor"]) = (0, .bool(count == 1), .string("c\(count)"))
        }),
        Case("much left, and no more", page { page, _, _ in page["remaining"] = 5000 }),
    ]

    @Test(arguments: nonsense) func aServerWhosePagesMakeNoSense(_ one: Case) async throws { try await Self.play(one) }

    /// Each page is a good one, and has a cursor of its own.
    @Test func aServerThatNeverComesToAnEnd() async throws {
        let vault = try await HostileVault()
        let count = Count()
        let filler = Self.json(Self.item(vault.there(.changedThere)) { $0.kind = "folder" })
        Self.changing(vault, .pull) { page, _ in
            let count = count.next()
            if count > 1 { page["items"] = .array(Array(repeating: filler, count: 100)) }
            (page["hasMore"], page["nextCursor"], page["remaining"]) = (true, .string("c\(count)"), 10)
        }
        let outcome = try await vault.mine.syncing()
        #expect(outcome.stop == .unreadableReply && outcome.unverified.isEmpty && count.now < 110)
        try vault.expectNothingLost()
        Self.turnHonest(vault)
        for _ in 0..<2 { try await vault.mine.synced() }
        Self.expectSame(try vault.end(), try await Self.honestEnd.value)
    }

    // MARK: - Answers to a push

    /// Only to a push that has notes, as there are others for the deletion and the search.
    static func ofNotes(_ change: @escaping @Sendable (HostileVault, inout JSON, [WireItem]) -> Void) -> @Sendable (HostileVault) -> Void {
        { vault in
            changing(vault, .push) { answer, request in
                if request.pushed.contains(where: { $0.kind == "note" && !$0.gone }) { change(vault, &answer, request.pushed) }
            }
        }
    }

    static func refusal(_ id: String = Name.edited.id, _ copies: [String: WireItem] = [:]) -> JSONValue {
        .object(["kind": "note", "id": .string(id)].merging(copies.mapValues(json)) { $1 })
    }

    /// It took the edited note, and says that it didn't.
    static func refusing(_ copies: @escaping @Sendable (HostileVault, [WireItem]) -> [String: WireItem]) -> @Sendable (HostileVault) -> Void {
        ofNotes { vault, answer, items in
            answer["accepted"] = answer["accepted"]!.without(Name.edited.id)
            answer["rejected"] = .array([refusal(Name.edited.id, copies(vault, items))])
        }
    }

    /// It takes nothing of these, and gives what it has for the reason.
    static func refusingAll(_ which: @escaping @Sendable (WireItem) -> Bool) -> @Sendable (HostileVault) -> Void {
        { vault in
            vault.server.change { state in
                state.before = { request in
                    guard Route.push.is(request), request.pushed.contains(where: which) else { return nil }
                    let items = request.pushed.filter(which)
                    // The others can wait for the next request
                    guard items.count == request.pushed.count else { return .status(400) }
                    return accepted([], rejected: items.map { item in
                        guard case .object(var refusal) = refusal(item.id, ["head": vault.there(item.kind, item.id)]) else { return .null }
                        refusal["kind"] = .string(item.kind)
                        return .object(refusal)
                    })
                }
            }
        }
    }

    static let pushNonsense: [Case] = [
        Case("a note taken that it wasn't sent", ofNotes { vault, answer, _ in answer["accepted"]!.append(named(vault.there(.clean))) }),
        Case("one taken twice", ofNotes { _, answer, _ in answer["accepted"]!.append(answer["accepted"]!.list[0]) }),
        Case("one both taken and refused", ofNotes { _, answer, _ in answer["rejected"] = .array([refusal()]) }),
        Case("another revision taken", ofNotes { vault, answer, _ in
            answer["accepted"] = .array(answer["accepted"]!.list.map { value in
                guard case .object(var item) = value, item["id"] == .string(Name.edited.id) else { return value }
                item["rev"] = .string(vault.there(.clean).rev)
                return .object(item)
            })
        }),
        Case("a note refused that it wasn't sent", ofNotes { _, answer, _ in answer["rejected"] = .array([refusal(Name.clean.id)]) }),
        Case("one refused twice", ofNotes { _, answer, _ in
            answer["accepted"] = answer["accepted"]!.without(Name.edited.id)
            answer["rejected"] = .array([refusal(), refusal()])
        }),
        Case("nothing said of one", ofNotes { _, answer, _ in answer["accepted"] = answer["accepted"]!.without(Name.edited.id) }),
        Case("a note passed over like a version", ofNotes { _, answer, _ in
            answer["accepted"] = answer["accepted"]!.without(Name.edited.id)
            answer["skipped"] = .array([refusal()])
        }),
        Case("a version refused like a note", changing(.push) { answer, request in
            guard let version = request.pushed.first(where: { $0.kind == "version" }) else { return }
            answer["accepted"] = answer["accepted"]!.without(version.id)
            answer["rejected"] = .array([.object(["kind": "version", "id": .string(version.id)])])
        }),
        Case("files missing without end", ofNotes { _, answer, _ in
            answer["missingBlobs"] = .array((0..<1001).map { _ in .string(UUID().uuidString) })
        }),
    ].map { $0.stops(.unreadableReply) }

    /// Every note of a large account, refused or not to be opened: what is kept of that has an end, and the
    /// user is still told how much it is.
    @Test(arguments: [true, false]) func aLotThatCannotBeVerifiedIsCounted(isPush: Bool) async throws {
        let device = try SealedDevice()
        let ids = try (0..<1_003).map { try device.note("\($0)") }
        if isPush {
            device.server.change { state in
                state.before = { request in
                    guard request.name == "v2/sync/push" else { return nil }
                    let refused = JSONValue.array(request.pushed.filter { !$0.isVersion }.map {
                        .object(["kind": .string($0.kind), "id": .string($0.id), "head": .null, "ancestor": .null])
                    })
                    let none = JSONValue.array([])
                    let skipped = JSONValue.array(request.pushed.filter(\.isVersion).map {
                        .object(["kind": .string($0.kind), "id": .string($0.id)])
                    })
                    return FakeSealedServer.json(["accepted": none, "rejected": refused, "skipped": skipped, "missingBlobs": none])
                }
            }
        } else {
            for id in ids { device.server.plant(WireItem(id: id), in: device.account) }
        }
        for _ in 1...2 {
            let outcome = try await device.syncing()
            #expect(outcome.unverified.count == 1_000 && outcome.unrecorded == 3)
        }
    }

    static let pushLies: [Case] = [
        Case("files missing that nothing names", ofNotes { _, answer, _ in
            answer["missingBlobs"] = .array((0..<1000).map { _ in .string(UUID().uuidString) })
        }),
        Case("a file missing that it has, and wasn't sent the name of", ofNotes { vault, answer, _ in
            answer["missingBlobs"] = .array([.string(vault.here.id)])
        }),
        Case("a note refused, and not for what", refusing { _, _ in [:] })
            .unverified({ _ in ["note \(Name.edited.id) noHead"] }, .byItself),
        Case("a note refused for its own older state", refusing { vault, _ in ["head": vault.old[.edited]!] })
            .unverified({ _ in ["note \(Name.edited.id) contradiction"] }, .byItself),
        Case("a note refused for the very state that it was sent", refusing { _, items in ["head": items.first { $0.id == Name.edited.id }!] })
            .unverified({ _ in ["note \(Name.edited.id) contradiction"] }, .byItself),
        Case("a note refused for another one", refusing { vault, _ in ["head": vault.there(.changedThere)] })
            .unverified({ _ in ["note \(Name.edited.id) unreadable"] }, .byItself),
        Case("a note refused for another one under its id", refusing { vault, _ in
            ["head": item(vault.there(.changedThere)) { $0.id = Name.edited.id }]
        }).unverified({ _ in ["note \(Name.edited.id) sealed"] }, .byItself),
        Case("a deletion refused for what it deletes", refusingAll { $0.id == Name.deleted.id })
            .unverified({ _ in ["note \(Name.deleted.id) contradiction"] }, .byItself),
        Case("a search refused for its own older state", { vault in refusingAll { $0.id == vault.search }(vault) })
            .unverified({ ["search \($0.search) contradiction"] }, .byItself),
        Case("a version taken as another one", changing(.push) { answer, request in
            let versions = Set(request.pushed.filter { $0.noteId == Name.history.id }.map(\.id))
            answer["accepted"] = .array(answer["accepted"]!.list.map { value in
                guard case .object(var item) = value, case .string(let id)? = item["id"], versions.contains(id) else { return value }
                item["rev"] = .string(SyncKeys.newToken())
                return .object(item)
            })
        }).remains { vault, end in
            // It goes up under another id each time, and the server has it each time
            let version = vault.before.versions[vault.unsentVersion]!
            (end.versions[version], end.versionsThere[version]) = (4, 4)
        },
        Case("a note that is bad, by itself or with others", { vault in
            vault.server.change { $0.isBad = { $0.id == Name.edited.id } }
        }).holdsBack { _ in ["note \(Name.edited.id)"] },
        Case("everything called bad", { vault in
            vault.server.change { $0.before = { Route.push.is($0) || Route.putFile.is($0) ? .status(400) : nil } }
        }).stops(.unreadableReply),
        Case("files taken, and all else called bad", answering(.push) { _, _ in .status(400) })
            .holdsBack(allUnsent),
        Case("everything called too large", answering(.push) { _, _ in .status(413) })
            .holdsBack(allUnsent),
        Case("no room for anything", { vault in vault.server.change { $0.isFull = true } })
            .stops(.overQuota).holdsBack { ["file \($0.fresh.id)"] },
    ]

    /// But for the file. What goes up is put into history first, and that goes up with it.
    static let allUnsent: @Sendable (HostileVault) -> Set<String> = { vault in
        let versions = (try? vault.mine.read { db in
            try String.fetchAll(db, sql: "SELECT version_key FROM note_versions WHERE sent = 0 AND note_id IN (?, ?, ?)", arguments: [
                Name.edited.id, Name.fresh.id, Name.history.id,
            ])
        }) ?? []
        return Set(["note \(Name.edited.id)", "note \(Name.fresh.id)", "note \(Name.deleted.id)", "search \(vault.search)"]
            + versions.map { "version \($0)" })
    }

    @Test(arguments: pushNonsense + pushLies) func aServerThatAnswersAPushWith(_ one: Case) async throws { try await Self.play(one) }

    /// A server can't be made to give the right one, but a wrong one is only there to be looked at.
    @Test func aGenuineVersionOfAnotherNoteIsNoCommonAncestor() async throws {
        let vault = try await HostileVault()
        let theirs = HostileVault.marked("edited there")
        let chain = try #require(try vault.mine.notes.get(id: Name.edited.id, key: SealedDevice.key)).hashChain
        try vault.mine.plant(Name.edited.id, theirs, chain: [SyncKeys.newToken()] + chain.dropFirst())
        let other = vault.there("version", vault.versionThere)
        let given = Count()
        Self.changing(vault, .push) { answer, _ in
            answer["rejected"] = .array(answer["rejected"]!.list.map { value in
                guard case .object(var refusal) = value else { return value }
                given.next()
                refusal["ancestor"] = Self.json(Self.item(other) { $0.noteId = Name.edited.id })
                return .object(refusal)
            })
        }
        let outcome = try await vault.mine.synced()
        #expect(outcome.conflictNoteIds == [Name.edited.id] && outcome.unverified.isEmpty && given.now == 1)
        let conflict = try #require(try vault.mine.conflict(Name.edited.id))
        #expect(conflict.serverContent == theirs && conflict.localContent == HostileVault.marked("edited"))
        #expect(conflict.ancestor?.content != HostileVault.marked("older there"))
    }

    // MARK: - Another vault all of a sudden

    static let otherVaults: [(name: String, stop: SealedSyncStop, change: JSON)] = [
        ("an older one", .lowerGeneration, ["generation": 0, "state": "empty"]),
        ("a newer one", .needsKey, ["generation": 2]),
        ("one with another key", .needsKey, ["keyId": .string(SyncKeys.newToken())]),
        ("empty", .serverEmpty, ["state": "empty"]),
        ("one from before sealed sync", .needsUpgrade, ["state": "legacy"]),
        ("the same as before", .moving, [:]),
    ]

    /// Says so from the given time on that it's asked.
    static func saying(_ change: JSON, from first: Int) -> @Sendable (HostileVault) -> Void {
        { vault in
            let asked = Count()
            changing(vault, .vault) { reply, _ in
                guard asked.next() >= first else { return }
                reply.merge(change) { $1 }
                if change["state"] != nil { for field in ["keyId", "wrappedKey", "keyUpdatedAt"] { reply[field] = nil } }
            }
        }
    }

    static let vaults: [Case] = otherVaults.flatMap { other in
        let mends = other.change["generation"] == 2 ? Mends.neverBySyncing : .byItself
        let atOnce = Case("\(other.name), at once", saying(other.change, from: 1)).stops(other.stop).mends(mends)
        return (other.change.isEmpty ? [] : [atOnce]) + [Route.push, .pull, .getFile, .putFile].map { route in
            Case("\(other.name), asked why it refused a \(route)", { vault in
                saying(other.change, from: 2)(vault)
                vault.server.change { $0.before = { route.is($0) ? FakeSealedServer.refuse(409, "vault_changed") : nil } }
            }).stops(other.stop).mends(mends)
        }
    }

    @Test(arguments: vaults) func aServerThatSaysThatTheVaultIs(_ one: Case) async throws { try await Self.play(one) }

    @Test func nothingIsSentToAnotherVault() async throws {
        for other in Self.otherVaults.dropLast() {
            let vault = try await HostileVault()
            Self.saying(other.change, from: 1)(vault)
            _ = try await vault.mine.syncing()
            #expect(vault.requests.map(\.name) == ["v2/vault"], "\(other.name)")
        }
    }

    // MARK: - The answer to another request

    static let crossed: [Case] = {
        let replies: [(name: String, of: Route?, reply: @Sendable (HostileVault) -> Reply)] = [
            ("a pull's answer", .pull, { vault in
                FakeSealedServer.json(["items": JSONValue.array([json(vault.there(.changedThere))]), "nextCursor": "c",
                                       "hasMore": false, "remaining": 0, "inboxCount": 0])
            }),
            ("a push's answer", .push, { _ in accepted([]) }),
            ("an item", .item, { FakeSealedServer.json($0.there(.changedThere)) }),
            ("the vault's answer", .vault, { _ in
                FakeSealedServer.json(["state": "ready", "generation": 1, "keyId": .string(ChangeVault.syncKeys.keyId),
                                       "wrappedKey": "opaque", "keyUpdatedAt": "then", "sealedSync": true] as JSON)
            }),
            ("a file", .getFile, { vault in
                .parts(200, [vault.server.vault(of: vault.mine.account).blobs[vault.awaited.id]!])
            }),
            ("null", nil, { _ in FakeSealedServer.json(JSONValue.null) }),
            ("no JSON", nil, { _ in .status(200, "<html>zq</html>") }),
        ]
        return replies.flatMap { reply in
            [Route.vault, .push, .pull].filter { $0 != reply.of }.map { route in
                Case("\(reply.name) to a \(route)", answering(route) { vault, _ in reply.reply(vault) }).stops(.unreadableReply)
            } + [
                // Of another note, if it's an item
                Case("\(reply.name) for a note", { vault in
                    answering(.item) { vault, _ in reply.reply(vault) }(vault)
                    vault.server.change { $0.isSkipped = { $0.noteId == Name.history.id } }
                }).stops(.unreadableReply),
                // Whatever it says, that is a yes, though it has stored nothing
                Case("\(reply.name) to a file that is sent", answering(.putFile) { vault, _ in reply.reply(vault) }),
            ] + (reply.of == .getFile ? [] : [
                Case("\(reply.name) for a file", answering(.getFile) { vault, _ in reply.reply(vault) })
                    .unverified { ["file \($0.awaited.id) sealed"] },
            ])
        }
    }()

    @Test(arguments: crossed) func aServerThatGives(_ one: Case) async throws { try await Self.play(one) }

    // MARK: - Files

    static let wrongFiles: [Case] = {
        let ways: [(String, @Sendable (HostileVault, Data) -> Data)] = [
            ("another file", { vault, _ in vault.server.vault(of: vault.mine.account).blobs[vault.here.id]! }),
            ("an item", { vault, _ in Data(base64Encoded: vault.there(.clean).data)! }),
            ("only the start of it", { _, file in file.dropLast() }),
            ("more than there is", { _, file in file + [0] }),
            ("an empty one", { _, _ in Data() }),
        ]
        return ways.map { name, make in
            Case(name, answering(.getFile) { vault, _ in
                .parts(200, [make(vault, vault.server.vault(of: vault.mine.account).blobs[vault.awaited.id]!)])
            }).unverified { ["file \($0.awaited.id) sealed"] }
        }
    }()

    @Test(arguments: wrongFiles) func aServerThatGivesAWrongFile(_ one: Case) async throws { try await Self.play(one) }

    // MARK: - Too much

    /// Spaces before an answer that would do, so that only the size is wrong. Nothing of it is kept.
    @Test func aReplyWithoutEndIsCutOff() async throws {
        let megabyte = Data(repeating: UInt8(ascii: " "), count: 1024 * 1024)
        for (route, most) in [(Route.vault, 1), (.push, 64), (.pull, 64), (.item, 64), (.putFile, 1), (.getFile, 100)] {
            let vault = try await HostileVault()
            let asked = Count()
            vault.server.change { state in
                // So that it's asked for the note
                if route == .item { state.isSkipped = { $0.noteId == Name.history.id } }
                state.before = { request in
                    guard route.is(request) else { return nil }
                    asked.next()
                    return .parts(200, Array(repeating: megabyte, count: most + 1))
                }
            }
            let outcome = try await vault.mine.syncing()
            #expect(outcome.stop == .replyTooLarge && outcome.failure == nil && asked.now > 0, "\(route)")
            #expect(outcome.hasPulled == ![Route.vault, .pull].contains(route), "\(route)")
            #expect(outcome.unverified.isEmpty && outcome.heldBack.isEmpty, "\(route)")
            try vault.expectNothingLost("\(route)")
            Self.turnHonest(vault)
            for _ in 0..<2 { try await vault.mine.synced() }
            try vault.expectOnlyWrittenSent()
            Self.expectSame(try vault.end(), try await Self.honestEnd.value)
        }
    }

    // MARK: - A byte that the server changed

    /// Every byte of the version, the nonce and the tag, and of the rest one in nine.
    private static func spoilt(_ bytes: Data) -> [Data] {
        bytes.indices.filter { $0 < 13 || $0 >= bytes.count - 16 || $0 % 9 == 0 }.map { place in
            var changed = bytes
            changed[place] ^= 1 << (place % 8)
            return changed
        }
    }

    @Test func noItemOpensWithAByteChanged() async throws {
        let vault = try await HostileVault()
        let mine = vault.mine
        // What the editor saves in the first one goes up in the next
        for _ in 0..<2 { try await mine.synced() }
        let taken = HostileVault.marked("taken")
        // Each would change something if it was taken
        let clean = try #require(try mine.stored(Name.clean.id))
        let chain = try #require(try mine.notes.get(id: Name.clean.id, key: SealedDevice.key)).hashChain
        var search = try #require(try mine.storedSearch(vault.searchThere))
        search.name = try ChangeVault.sealed(taken)
        let ofSearch = try Chain.extend(search.chainItem(token: #require(search.contentHash)), with: SyncKeys.newToken())
        try search.revise(to: ofSearch, accepted: search.contentHash)
        let version = UUID().uuidString.lowercased()
        var changed = clean
        changed.content = try ChangeVault.sealed(taken)
        (changed.contentHash, changed.parentHash) = (SyncKeys.newToken(), chain[0])
        changed.hashChain = try NoteRecord.encoded([changed.contentHash!] + chain)
        var newVersion = NoteVersionRecord.from(changed, reason: "sync")
        newVersion.versionKey = version
        let deleted = try #require(try mine.notes.get(id: Name.changedThere.id, key: SealedDevice.key)).hashChain
        let token = SyncKeys.newToken()
        let deletion = DeletionRecord(
            kind: "note", id: Name.changedThere.id, deletedAt: "2026-06-02T10:00:00.000Z", token: token,
            chain: try NoteRecord.encoded([token] + deleted), sent: true, acceptedToken: token
        )
        let genuine = [
            WireItem(try mine.items.outgoing(changed).item), WireItem(try mine.items.outgoing(newVersion).item),
            WireItem(try mine.items.outgoing(search).item), WireItem(try mine.items.outgoing(deletion).item),
        ]
        let bad = genuine.flatMap { item in
            Self.spoilt(Data(base64Encoded: item.data)!).map { bytes in Self.item(item) { $0.data = bytes.base64EncodedString() } }
        }
        #expect(bad.count > 4 * 29)

        let before = try VaultLook(mine)
        let count = Count()
        Self.changing(vault, .pull) { page, _ in
            let start = (count.next() - 1) * 100
            page["items"] = .array(bad.dropFirst(start).prefix(100).map(Self.json))
            (page["nextCursor"], page["hasMore"]) = (.string("c\(start)"), .bool(start + 100 < bad.count))
            page["remaining"] = 0
        }
        let outcome = try await mine.synced()
        #expect(Set(outcome.unverified.map { "\($0.kind) \($0.id) \($0.reason)" }) == Set(genuine.map { "\($0.name) sealed" }))
        #expect(try VaultLook(mine) == before && count.now == (bad.count + 99) / 100)

        // The very same as they were
        Self.turnHonest(vault)
        for item in genuine { vault.server.plant(item, in: mine.account) }
        try await mine.service.forceFullSync()
        let after = try VaultLook(mine)
        #expect(await mine.service.sealedOutcome?.unverified.isEmpty == true)
        #expect(after.notes[Name.clean.id]?.content == taken && after.versions[version]?.content == taken)
        #expect(after.searches[vault.searchThere]?.name == taken && after.notes[Name.changedThere.id]?.deleted == true)
    }

    @Test func noFileOpensWithAByteChanged() async throws {
        let vault = try await HostileVault()
        let genuine = vault.server.vault(of: vault.mine.account).blobs[vault.awaited.id]!
        let all = Self.spoilt(genuine)
        #expect(all.count > 29)
        let given = Count()
        vault.server.change { state in
            state.before = { request in
                Route.getFile.is(request) ? .parts(200, [all[(given.next() - 1) % all.count]]) : nil
            }
        }
        for _ in all {
            // It's asked for again once the app starts again
            let outcome = try await vault.mine.reopened().synced()
            #expect(outcome.unverified.map(\.id) == [vault.awaited.id])
            #expect(try vault.mine.fileText(vault.awaited) == nil)
        }
        #expect(given.now == all.count)
        Self.turnHonest(vault)
        let outcome = try await vault.mine.reopened().synced()
        #expect(outcome.unverified.isEmpty)
        #expect(try vault.mine.fileText(vault.awaited) == HostileVault.marked("awaited"))
    }

    // MARK: - 10,000 deletions

    /// A hundred at a time, whatever it's asked for.
    private static func give(_ items: [WireItem], in vault: HostileVault) {
        let count = Count()
        changing(vault, .pull) { page, _ in
            let start = (count.next() - 1) * 100
            page["items"] = .array(items.dropFirst(start).prefix(100).map(json))
            (page["nextCursor"], page["hasMore"]) = (.string("c\(start)"), .bool(start + 100 < items.count))
            page["remaining"] = .integer(Int64(max(0, items.count - start - 100)))
        }
    }

    @Test func deletionsMadeOfAGenuineOneDeleteNothing() async throws {
        let vault = try await HostileVault()
        let ids = vault.before.notes.keys.filter { $0 != Name.undone.id } + (0..<10_000).map { _ in UUID().uuidString.lowercased() }
        Self.give(ids.map { id in Self.item(vault.undoneDeletion) { $0.id = id } }, in: vault)
        let outcome = try await vault.mine.synced()
        #expect(outcome.lostByServer.isEmpty && outcome.unverified.count == 1_000)
        #expect(outcome.unrecorded == ids.count - 1_000)
        try vault.expectNothingLost()
        Self.turnHonest(vault)
        vault.mine.clock.pass(days: 31)
        for _ in 0..<2 { try await vault.mine.synced() }
        Self.expectSame(try vault.end(), try await Self.honestEnd.value)
    }

    /// Whoever has a device of the account can make genuine ones. The notes are in the bin then, and
    /// the user is asked about them. An unsent edit stays where it is.
    @Test func deletionsByAnotherDeviceOnlyFillTheBin() async throws {
        let vault = try await HostileVault()
        let mine = vault.mine
        var live = vault.before.notes.values.filter { !$0.deleted && $0.id != Name.conflict.id }.map(\.id)
        for number in 0..<8 { live.append(try mine.note(HostileVault.marked("one more \(number)"))) }
        for _ in 0..<2 { try await mine.synced() }
        let before = try VaultLook(mine)
        func deletion(_ id: String, after chain: [String]) throws -> WireItem {
            let token = SyncKeys.newToken()
            return WireItem(try mine.items.outgoing(DeletionRecord(
                kind: "note", id: id, deletedAt: "2026-06-02T10:00:00.000Z", token: token,
                chain: try NoteRecord.encoded([token] + chain.prefix(49)), sent: true, acceptedToken: token
            )).item)
        }
        var all = try live.map { id in
            try deletion(id, after: try #require(try mine.notes.get(id: id, key: SealedDevice.key)).hashChain)
        }
        for _ in 0..<10_000 { all.append(try deletion(UUID().uuidString.lowercased(), after: [])) }
        let kept = HostileVault.marked("kept")
        try mine.edit(Name.clean.id, kept)
        Self.give(all, in: vault)
        vault.server.change { $0.before = { Route.push.is($0) ? .status(500) : nil } }
        let told = OSAllocatedUnfairLock(initialState: [SyncChanges]())
        await mine.service.setPostSyncHandler { changes in told.withLock { $0.append(changes) } }

        let outcome = try await mine.syncing()
        #expect(outcome.stop == .serverFault && outcome.hasPulled && outcome.unverified.isEmpty)
        let now = try VaultLook(mine)
        for id in live where id != Name.clean.id {
            var binned = before.notes[id]
            binned?.deleted = true
            #expect(now.notes[id] == binned)
        }
        #expect(now.notes[Name.clean.id]?.content == kept && now.notes[Name.clean.id]?.deleted == false)
        #expect(now.files == before.files && Set(before.versions.values).isSubset(of: now.versions.values))
        #expect(told.withLock { $0.contains(where: \.removesManyNotes) })
    }

    // MARK: - What gets out

    /// Whatever a server puts into its errors, none of it is shown, logged or stored.
    @Test func anErrorThatQuotesTheNotesGoesNoFurther() async throws {
        for status in [400, 401, 403, 404, 409, 413, 500, 503, 507] {
            let vault = try await HostileVault()
            let logged = OSAllocatedUnfairLock(initialState: [String]())
            vault.server.change { state in
                state.before = { request in
                    if Route.vault.is(request) { return nil }
                    return .status(status, #"{"error":"\#(HostileVault.mark)","code":"\#(HostileVault.mark)"}"#)
                }
            }
            let outcome = try await Log.$listener.withValue({ line in logged.withLock { $0.append(line) } }) {
                try await vault.mine.syncing()
            }
            #expect(outcome.stop != nil && outcome.failure == nil, "\(status)")
            try vault.expectNoSecretOut(outcome, logged: logged.withLock { $0 })
            try vault.expectNothingLost("\(status)")
        }
    }
}

extension JSONValue: @retroactive ExpressibleByBooleanLiteral, @retroactive ExpressibleByIntegerLiteral,
    @retroactive ExpressibleByStringLiteral {
    public init(booleanLiteral value: Bool) { self = .bool(value) }
    public init(integerLiteral value: Int64) { self = .integer(value) }
    public init(stringLiteral value: String) { self = .string(value) }

    var list: [JSONValue] { if case .array(let list) = self { list } else { [] } }
    mutating func append(_ value: JSONValue) { self = .array(list + [value]) }

    /// Of answers, those about other items.
    func without(_ id: String) -> JSONValue {
        .array(list.filter { if case .object(let entry) = $0 { entry["id"] != .string(id) } else { true } })
    }
}
