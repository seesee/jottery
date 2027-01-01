import Foundation
import GRDB
import Testing

@testable import Jottery

// What a server answers to a move (docs/sync-protocol.md, "Moving an account"), as cases that run against the fake
// one, and the real one if the environment says where it is. The web client has the same, under the same names.

/// What the cases need of a server. Each account has two devices.
protocol MoveLab: Sendable {
    /// An account with a key, of generation 1.
    func ready() async throws -> (TestDevice, TestDevice)
    /// One that has synced nothing but with version 1, without a wrapped key.
    func legacy() async throws -> (TestDevice, TestDevice)
    /// A ready one that may store so much, on a server that enforces quotas.
    func withQuota(_ bytes: Int) async throws -> (TestDevice, TestDevice)
    /// A ready one on a server that lets no account move.
    func whereOff() async throws -> (TestDevice, TestDevice)
    /// Delete the server's notes, as the person can.
    func empty(_ device: TestDevice) async throws
    /// Delete the device, as the person can.
    func revoke(_ device: TestDevice) async throws
    /// Nothing is heard of the move of an account for so long.
    func beQuiet(_ device: TestDevice, minutes: Int) async throws
}

struct FakeMoveLab: MoveLab {
    let server = FakeSealedServer()

    private func two() -> (TestDevice, TestDevice) {
        let first = server.account()
        return (TestDevice(first, server.configuration), TestDevice(server.account(like: first), server.configuration))
    }

    func ready() -> (TestDevice, TestDevice) { two() }

    func legacy() -> (TestDevice, TestDevice) {
        let made = two()
        server.vault(of: made.0.account) { ($0.state, $0.generation, $0.keyId, $0.old) = ("legacy", 0, "", OldAccount()) }
        return made
    }

    func withQuota(_ bytes: Int) -> (TestDevice, TestDevice) {
        server.change { $0.quota = bytes }
        return two()
    }

    func whereOff() -> (TestDevice, TestDevice) {
        server.change { $0.isSealedSyncOn = false }
        return two()
    }

    func empty(_ device: TestDevice) { server.vault(of: device.account) { $0.empty(at: $0.generation + 1) } }
    func revoke(_ device: TestDevice) { server.revoke(device.account) }

    func beQuiet(_ device: TestDevice, minutes: Int) {
        let now = server.change { $0.now }
        server.vault(of: device.account) { $0.move?.activeAt = now.addingTimeInterval(-TimeInterval(minutes * 60)) }
    }
}

struct MoveAcceptanceCase: Sendable, CustomTestStringConvertible {
    let testDescription: String
    let run: @Sendable (any MoveLab) async throws -> Void

    init(_ name: String, _ run: @escaping @Sendable (any MoveLab) async throws -> Void) {
        (testDescription, self.run) = (name, run)
    }
}

/// The requests of a move, as a device sends them.
private struct Mover {
    struct Started: Decodable, Equatable { let moveId: String, generation: Int }
    struct Listed: Decodable, Hashable { let kind, id, rev: String }
    struct Contents: Decodable {
        let moveId: String, generation: Int, items: [Listed], blobs: [String], after: String?
        var isEmpty: Bool { items.isEmpty && blobs.isEmpty && after == nil }
    }
    private struct Put: Encodable { let moveId: String, items: [WireItem] }

    static let path = "v2/vault/next"
    static let keyId = "AAAAAAAAAAAAAAAAAAAAAA"
    let device: TestDevice

    init(_ device: TestDevice) { self.device = device }

    private func read<Value: Decodable>(_ answer: TestDevice.Answer, _ status: Int) throws -> Value {
        try #require(answer.status == status)
        return try JSONDecoder().decode(Value.self, from: answer.body)
    }

    func starting(_ body: String = "{}") async throws -> TestDevice.Answer { try await device.ask("POST", Self.path, Data(body.utf8)) }
    func start(_ body: String = "{}") async throws -> Started { try read(await starting(body), 201) }

    func listing(_ after: String? = nil) async throws -> TestDevice.Answer {
        try await device.ask("GET", Self.path + (after.map { "?after=\(SyncEndpoint.encodeComponent($0))" } ?? ""))
    }

    func list(_ after: String? = nil) async throws -> Contents { try read(await listing(after), 200) }

    func putting(_ moveId: String, _ items: [WireItem]) async throws -> TestDevice.Answer {
        try await device.ask("PUT", "\(Self.path)/items", JSONEncoder().encode(Put(moveId: moveId, items: items)))
    }

    func put(_ moveId: String, _ items: WireItem..., at location: SourceLocation = #_sourceLocation) async throws {
        let answer = try await putting(moveId, items)
        #expect(answer.status == 204 && answer.body.isEmpty, sourceLocation: location)
    }

    func putFile(_ moveId: String, _ id: String, bytes: Int = 29) async throws -> Int {
        try await device.ask("PUT", "\(Self.path)/blobs/\(id)?moveId=\(moveId)", Data(count: bytes)).status
    }

    func givingUp(_ moveId: String) async throws -> TestDevice.Answer { try await device.ask("DELETE", "\(Self.path)?moveId=\(moveId)") }

    /// What it would say if the device had read all there is, but for `over`.
    func commit(_ moveId: String, _ over: [String: JSONValue] = [:]) async throws -> TestDevice.Answer {
        let listed = try await listing()
        let contents = listed.status == 200 ? try JSONDecoder().decode(Contents.self, from: listed.body) : nil
        let vault = try await device.ask("GET", "v2/vault").fields
        let readUpTo = vault["state"] == .string("ready") && over["readUpTo"] == nil ? try await device.page(limit: 500).nextCursor : ""
        let body: [String: JSONValue] = [
            "moveId": .string(moveId), "keyId": .string(Self.keyId), "wrappedKey": .string("new"),
            "keyUpdatedAt": vault["keyUpdatedAt"] ?? .null, "items": .integer(Int64(contents?.items.count ?? 0)),
            "blobs": .integer(Int64(contents?.blobs.count ?? 0)), "readUpTo": .string(readUpTo),
        ]
        return try await device.ask("POST", "\(Self.path)/commit", JSONEncoder().encode(body.merging(over) { $1 }))
    }

    func absent(_ moveId: String, _ over: [String: JSONValue] = [:]) async throws -> (items: [String], files: [String]) {
        struct Refusal: Decodable { struct Absent: Decodable { let items: [Name], blobs: [String] }; struct Name: Decodable { let kind, id: String }; let absent: Absent }
        let refusal: Refusal = try read(await commit(moveId, over), 409)
        return (refusal.absent.items.map { "\($0.kind) \($0.id)" }.sorted(), refusal.absent.blobs)
    }
}

private func newId() -> String { UUID().uuidString.lowercased() }

private func version(of note: WireItem) -> WireItem { WireItem(kind: "version", noteId: note.id, rev: note.rev) }

private func changed(_ item: WireItem, _ change: (inout WireItem) -> Void = { _ in }) -> WireItem {
    var item = item
    (item.ancestors, item.rev) = ([item.rev] + item.ancestors, SyncKeys.newToken())
    change(&item)
    return item
}

/// The same device, once it knows that the account has another key.
private func following(_ device: TestDevice, generation: Int, _ configuration: URLSessionConfiguration) -> TestDevice {
    let now = device.account
    return TestDevice(
        TestAccount(endpoint: now.endpoint, apiKey: now.apiKey, generation: generation, keyId: Mover.keyId), configuration
    )
}

extension TestDevice {
    fileprivate func after(generation: Int) -> TestDevice { following(self, generation: generation, configuration) }
    fileprivate func vault() async throws -> [String: JSONValue] { try await ask("GET", "v2/vault").fields }
    fileprivate func pullOld(_ cursor: String = "") async throws -> Answer {
        try await ask("POST", "v1/sync/pull", JSONEncoder().encode([
            "cursor": JSONValue.string(cursor), "limit": .integer(100), "knownNoteIds": .array([]), "knownAttachmentIds": .array([]),
        ]))
    }
}

private let mb = 1024 * 1024
private let at = JSONValue.string("2026-11-01T10:00:00.000Z")

/// Something of every kind in an account of version 1, and its names.
private struct OldThings {
    let note = newId(), gone = newId(), search = newId(), file = newId()
    let device: TestDevice
    var version: String { "\(note):1" }

    static let contents: [String: JSONValue] = [
        "createdAt": at, "modifiedAt": at, "content": .string("sealed by version 1"), "tags": .array([]), "pinned": .bool(false),
        "archived": .bool(false), "deleted": .bool(false), "version": .integer(1), "attachments": .array([]),
    ]

    func push(_ lists: [String: JSONValue]) async throws -> TestDevice.Answer {
        let none = Dictionary(uniqueKeysWithValues: ["notes", "attachments", "versions", "savedSearches", "deletions"].map { ($0, JSONValue.array([])) })
        return try await device.ask("POST", "v1/sync/push", JSONEncoder().encode(none.merging(lists) { $1 }))
    }

    func note(_ id: String, files: [String] = []) -> JSONValue {
        let named = files.map { JSONValue.object([
            "id": .string($0), "filename": .string("name"), "mimeType": .string("text/plain"), "size": .integer(5), "data": .string($0),
        ]) }
        return .object(Self.contents.merging(["id": .string(id), "attachments": .array(named)]) { $1 })
    }

    /// Returns where a pull of all of it ends.
    func fill() async throws -> String {
        let held = Self.contents.merging([
            "versionKey": .string(version), "noteId": .string(note), "syncedAt": at, "contentHash": .string("hash"), "reason": .string("sync"),
        ]) { $1 }
        #expect(try await push([
            "notes": .array([note(note, files: [file]), note(gone)]), "versions": .array([.object(held)]),
            "attachments": .array([.object(["id": .string(file), "data": .string(Data("a file".utf8).base64EncodedString())])]),
            "savedSearches": .array([.object([
                "id": .string(search), "name": .string("name"), "query": .string("query"), "order": .integer(1), "createdAt": at,
                "modifiedAt": at, "deleted": .bool(false), "version": .integer(1),
            ])]),
        ]).status == 200)
        let deletion = JSONValue.object(["id": .string(gone), "deletedAt": .string("2026-11-02T10:00:00.000Z")])
        #expect(try await push(["deletions": .array([deletion])]).status == 200)
        return try await readUpTo()
    }

    func readUpTo(from cursor: String = "") async throws -> String {
        let page = try await device.pullOld(cursor).fields
        #expect(page["hasMore"] == .bool(false))
        guard case .string(let next)? = page["nextCursor"] else { throw CancellationError() }
        return next
    }
}

let moveAcceptanceCases = [
    MoveAcceptanceCase("gives a device its own move again, and refuses another with its name") { lab async throws in
        let (one, other) = try await lab.ready()
        let mine = Mover(one)
        let started = try await mine.start(#"{"takeOver":false}"#)
        #expect(started.generation > 1)
        #expect(try await mine.start() == started)
        #expect(try await mine.start(#"{"takeOver":true}"#) == started)
        guard case .object(var move)? = try await one.vault()["move"] else { throw CancellationError() }
        #expect(move["mine"] == .bool(true) && Set(move.keys) == ["device", "startedAt", "lastActivity", "mine"])
        move["mine"] = .bool(false)
        #expect(try await other.vault()["move"] == .object(move))
        for takeOver in [false, true] {
            let refused = try await Mover(other).starting(#"{"takeOver":\#(takeOver)}"#)
            #expect(refused.said == "409 move_in_progress")
            #expect(refused.fields["device"] == move["device"] && refused.fields["lastActivity"] == move["lastActivity"])
        }
        for body in [#"{"takeOver":null}"#, #"{"takeOver":"yes"}"#] { #expect(try await mine.starting(body).status == 400) }
    },

    MoveAcceptanceCase("lets another take over after a quarter of an hour, and keeps nothing of what was there") { lab async throws in
        let (one, other) = try await lab.ready()
        let (mine, theirs) = (Mover(one), Mover(other))
        let moveId = try await mine.start().moveId
        try await mine.put(moveId, WireItem())
        try await lab.beQuiet(one, minutes: 14)
        #expect(try await theirs.starting(#"{"takeOver":true}"#).status == 409)
        try await lab.beQuiet(one, minutes: 15)
        #expect(try await theirs.starting(#"{"takeOver":false}"#).status == 409)
        let taken = try await theirs.start(#"{"takeOver":true}"#)
        #expect(taken.moveId != moveId && taken.generation > 1)
        #expect(try await theirs.list().isEmpty)
        #expect(try await mine.putting(moveId, [WireItem()]).said == "409 move_lost")
        #expect(try await mine.putFile(moveId, newId()) == 409)
        #expect(try await mine.commit(moveId).said == "409 move_lost")
        #expect(try await mine.givingUp(moveId).said == "409 move_lost")
        #expect(try await mine.listing().status == 404)
        #expect(try await mine.starting().said == "409 move_in_progress")
    },

    MoveAcceptanceCase("lets another take over at once if the device was deleted") { lab async throws in
        let (one, other) = try await lab.ready()
        _ = try await Mover(one).start()
        try await lab.revoke(one)
        let refused = try await Mover(other).starting()
        #expect(refused.said == "409 move_in_progress" && refused.fields["device"] ?? .null == .null)
        _ = try await Mover(other).start(#"{"takeOver":true}"#)
    },

    MoveAcceptanceCase("lists what has arrived, a page at a time") { lab async throws in
        let (one, _) = try await lab.ready()
        let mine = Mover(one)
        #expect(try await mine.listing().status == 404)
        let started = try await mine.start()
        #expect(try await mine.list().isEmpty)
        let items = (0..<1999).map { WireItem(kind: $0 % 2 == 0 ? "search" : "note") }
        for part in [items.prefix(1000), items.dropFirst(1000)] { #expect(try await mine.putting(started.moveId, Array(part)).status == 204) }
        let files = [newId(), newId(), newId()].sorted()
        for id in files { #expect(try await mine.putFile(started.moveId, id) == 201) }
        let first = try await mine.list()
        #expect(Set(first.items) == Set(items.map { Mover.Listed(kind: $0.kind, id: $0.id, rev: $0.rev) }) && first.items.count == 1999)
        #expect(first.blobs == Array(files.prefix(1)) && first.moveId == started.moveId && first.generation == started.generation)
        let second = try await mine.list(first.after)
        #expect(second.items.isEmpty && second.blobs == Array(files.dropFirst()) && second.after == nil)
        for after in ["", "nonsense!"] { #expect(try await mine.listing(after).status == 400) }
    },

    MoveAcceptanceCase("replaces an item whatever it was built on, and takes versions without their note") { lab async throws in
        let (one, _) = try await lab.ready()
        let mine = Mover(one)
        let moveId = try await mine.start().moveId
        let (note, lonely) = (WireItem(), version(of: WireItem()))
        try await mine.put(moveId, note, lonely)
        try await mine.put(moveId, changed(note) { ($0.rev, $0.ancestors) = (note.rev, []) }, changed(lonely) { $0.ancestors = [] })
        let other = WireItem(id: note.id)
        try await mine.put(moveId, other)
        let listed = try await mine.list().items
        #expect(listed.count == 2 && listed.contains(Mover.Listed(kind: "note", id: note.id, rev: other.rev)))
        #expect(try await one.all() == [])
    },

    MoveAcceptanceCase("refuses what breaks a rule of a move, and stores none of it") { lab async throws in
        let (one, _) = try await lab.ready()
        let mine = Mover(one)
        let moveId = try await mine.start().moveId
        let good = WireItem()
        for bad in [WireItem(kind: "Note"), WireItem(id: ""), WireItem(id: "a\nb"), WireItem(rev: "short"), WireItem(data: WireItem.bytes(28))] {
            #expect(try await mine.putting(moveId, [good, bad]).status == 400, "\(bad)")
        }
        #expect(try await mine.putting(moveId, [good, good]).status == 400)
        #expect(try await mine.putting(moveId, (0..<1001).map { _ in WireItem() }).status == 413)
        // Sixteen MiB, though the account's own limit is five. One by itself always goes
        let large = (0..<3).map { _ in WireItem(data: WireItem.bytes(6 * mb)) }
        #expect(try await mine.putting(moveId, large).status == 413)
        #expect(try await mine.putting(moveId, [WireItem(data: WireItem.bytes(12 * mb))]).status == 413)
        #expect(try await mine.list().isEmpty)
        try await mine.put(moveId, large[1], large[2])
        #expect(try await mine.putting("another", [good]).said == "409 move_lost")
        #expect(try await one.ask("PUT", "\(Mover.path)/items", JSONEncoder().encode(["items": [good]])).status == 400)
    },

    MoveAcceptanceCase("keeps the first file of an id in the copy, and takes one over the account's limit") { lab async throws in
        let (one, _) = try await lab.ready()
        let mine = Mover(one)
        let (moveId, id) = (try await mine.start().moveId, newId())
        #expect(try await mine.putFile(moveId, id, bytes: 6 * mb) == 201)
        #expect(try await mine.putFile(moveId, id) == 200)
        #expect(try await mine.putFile(moveId, newId(), bytes: 28) == 400)
        #expect(try await mine.putFile("another", newId()) == 409)
        #expect(try await one.file(id).status == 404)
        #expect(try await mine.list().blobs == [id])
    },

    MoveAcceptanceCase("switches to the copy, and then answers the same commit again") { lab async throws in
        let (one, other) = try await lab.ready()
        let mine = Mover(one)
        let (note, gone, file) = (WireItem(), WireItem(), newId())
        try await one.push(note, gone, version(of: note), version(of: gone))
        #expect(try await one.put(file) == 201)
        let started = try await mine.start()
        let copies = try await one.all().map { held in
            WireItem(
                kind: held.kind, id: held.id, noteId: held.noteId, blobs: held.id == note.id ? [file] : [], gone: held.id == gone.id,
                data: WireItem.bytes(50)
            )
        }
        #expect(try await mine.putting(started.moveId, copies).status == 204)
        #expect(try await mine.putFile(started.moveId, file, bytes: 33) == 201)
        let sent = try await mine.commit(started.moveId)
        #expect(sent.status == 200 && sent.fields["generation"] == .integer(Int64(started.generation)))
        #expect(try await one.vault() == [
            "state": .string("ready"), "generation": .integer(Int64(started.generation)), "keyId": .string(Mover.keyId),
            "wrappedKey": .string("new"), "keyUpdatedAt": sent.fields["keyUpdatedAt"] ?? .null, "move": .null, "sealedSync": .bool(true),
        ])
        // By its key alone, whatever else it says
        let again = try await mine.commit(started.moveId, ["wrappedKey": .string("again"), "items": .integer(0), "readUpTo": .string("")])
        #expect(again.status == 200 && again.fields == sent.fields)
        #expect(try await mine.givingUp(started.moveId).said == "409 move_lost")
        #expect(try await mine.putting(started.moveId, [WireItem()]).said == "409 move_lost")

        #expect(try await other.pushing([WireItem()]).said == "409 vault_changed")
        let now = other.after(generation: started.generation)
        // But for the versions of what was deleted
        #expect(try await Set(now.all().map(\.name)) == Set(copies.filter { $0.noteId != gone.id }.map(\.name)))
        #expect(try await now.item("note", note.id) == copies.first { $0.name == note.name })
        #expect(try await now.file(file).body.count == 33)
    },

    MoveAcceptanceCase("says what is wrong with a commit, the first thing first, and changes nothing") { lab async throws in
        let (one, other) = try await lab.ready()
        let (mine, note) = (Mover(one), WireItem())
        try await one.push(note)
        let moveId = try await mine.start().moveId
        let before = try await one.vault()
        let late: [String: JSONValue] = ["readUpTo": .string("nonsense"), "items": .integer(5)]
        for bad: [String: JSONValue] in [
            ["keyId": .string("short")], ["wrappedKey": .string("")], ["keyId": .string(one.account.keyId)], ["items": .null], ["readUpTo": .null],
        ] { #expect(try await mine.commit(moveId, bad).status == 400, "\(bad)") }
        #expect(try await mine.commit(moveId, ["wrappedKey": .string(String(repeating: "x", count: 8193))]).status == 413)
        let many = (0..<6000).map { JSONValue.string("\($0)".padding(toLength: 190, withPad: "x", startingAt: 0)) }
        #expect(try await mine.commit(moveId, ["leftBehind": .object(["blobs": .array(many)])]).status == 413)
        #expect(try await mine.commit("another", ["keyUpdatedAt": .string("earlier")]).said == "409 move_lost")
        for time in [JSONValue.string("earlier"), .null] {
            #expect(try await mine.commit(moveId, late.merging(["keyUpdatedAt": time]) { $1 }).said == "409 key_changed")
        }
        #expect(try await mine.commit(moveId, late).said == "409 copy_changed")
        #expect(try await mine.commit(moveId, ["readUpTo": .string("v2.9.9")]).said == "409 copy_changed")
        for name in ["items", "blobs"] {
            let short = try await mine.commit(moveId, [name: .integer(1)])
            #expect(short.said == "409 copy_incomplete" && short.fields["absent"] == nil)
        }
        #expect(try await mine.absent(moveId) == ([note.name], []))
        try await mine.put(moveId, note)

        // Everybody else goes on meanwhile
        let (read, file) = (JSONValue.string(try await one.page().nextCursor), newId())
        try await other.push(changed(note) { $0.blobs = [file] })
        #expect(try await mine.commit(moveId, ["readUpTo": read]).said == "409 copy_changed")
        let then = JSONValue.string(try await one.page().nextCursor)
        #expect(try await other.put(file) == 201)
        #expect(try await mine.commit(moveId, ["readUpTo": then]).said == "409 copy_changed")
        _ = try await other.putKey("another", replace: true)
        #expect(try await mine.commit(moveId, ["keyUpdatedAt": before["keyUpdatedAt"]!]).said == "409 key_changed")
        let after = try await one.vault()
        #expect(after["generation"] == .integer(1) && after["keyId"] == before["keyId"])
    },

    MoveAcceptanceCase("names what the copy lacks, files that nothing names too, unless it is left behind") { lab async throws in
        let (one, _) = try await lab.ready()
        let mine = Mover(one)
        let (note, gone, search, file) = (WireItem(), WireItem(gone: true), WireItem(kind: "search"), newId())
        let version = version(of: note)
        try await one.push(note, gone, search, version)
        #expect(try await one.put(file) == 201)
        let started = try await mine.start()
        #expect(try await mine.absent(started.moveId) == ([note, gone, search, version].map(\.name).sorted(), [file]))
        let left = JSONValue.object(["items": .array([note.id, "never there"].map { .object(["kind": .string("note"), "id": .string($0)]) })])
        #expect(try await mine.absent(started.moveId, ["leftBehind": left]).items == [gone, search, version].map(\.name).sorted())
        // The versions of what is deleted in the copy go with it
        try await mine.put(started.moveId, changed(note) { $0.gone = true }, gone, search)
        #expect(try await mine.absent(started.moveId) == ([], [file]))
        #expect(try await mine.commit(started.moveId, ["leftBehind": .object(["blobs": .array([.string(file)])])]).status == 200)
        #expect(try await one.after(generation: started.generation).file(file).status == 404)
    },

    MoveAcceptanceCase("names a thousand at most") { lab async throws in
        let (one, _) = try await lab.ready()
        #expect(try await one.pushing((0..<999).map { _ in WireItem() }).status == 200)
        for _ in 1...3 { #expect(try await one.put(newId()) == 201) }
        var page = try await one.page(limit: 500)
        while page.hasMore { page = try await one.page(page.nextCursor, limit: 500) }
        let absent = try await Mover(one).absent(Mover(one).start().moveId, ["readUpTo": .string(page.nextCursor)])
        #expect(absent.items.count == 999 && absent.files.count == 1)
    },

    MoveAcceptanceCase("moves an account of version 1, which is closed to it from then on") { lab async throws in
        let (one, other) = try await lab.legacy()
        let mine = Mover(one)
        let old = OldThings(device: one)
        let read = JSONValue.string(try await old.fill())
        let started = try await mine.start()
        #expect(started.generation == 1)

        #expect(try await one.ask("GET", "v1/auth/wrapped-key").status == 404)
        let wrapped = #"{"blob":"old","kdfVersion":1,"kdfIterations":1000000,"replace":false}"#
        #expect(try await other.ask("PUT", "v1/auth/wrapped-key", Data(wrapped.utf8)).status < 300)
        #expect(try await mine.commit(started.moveId, ["readUpTo": read]).said == "409 key_changed")
        let key = try await one.ask("GET", "v1/auth/wrapped-key").fields
        #expect(key["blob"] == .string("old") && key["kdfVersion"] == .integer(1) && key["kdfIterations"] == .integer(1_000_000))
        let time = try #require(key["updatedAt"])
        #expect(try await mine.commit(started.moveId, ["keyUpdatedAt": time]).said == "409 copy_changed")

        let names = ["note \(old.note)", "note \(old.gone)", "search \(old.search)", "version \(old.version)"]
        #expect(try await mine.absent(started.moveId, ["keyUpdatedAt": time, "readUpTo": read]) == (names.sorted(), [old.file]))
        try await mine.put(
            started.moveId, WireItem(id: old.note), WireItem(id: old.gone, gone: true), WireItem(kind: "search", id: old.search),
            WireItem(kind: "version", id: old.version, noteId: old.note)
        )
        #expect(try await mine.putFile(started.moveId, old.file) == 201)

        // Another device still syncs as it always has
        let late = newId()
        #expect(try await old.push(["notes": .array([old.note(late)])]).status == 200)
        #expect(try await mine.commit(started.moveId, ["keyUpdatedAt": time, "readUpTo": read]).said == "409 copy_changed")
        try await mine.put(started.moveId, WireItem(id: late))
        guard case .string(let before) = read else { return }
        let readUpTo = JSONValue.string(try await old.readUpTo(from: before))
        #expect(try await mine.commit(started.moveId, ["keyUpdatedAt": time, "readUpTo": readUpTo]).status == 200)

        #expect(try await one.vault()["generation"] == .integer(1))
        #expect(try await other.after(generation: 1).all().count == 5)
        #expect(try await other.pullOld().said == "426 update_required")
        for path in ["v1/sync/attachments/\(old.file)", "v1/auth/wrapped-key"] { #expect(try await other.ask("GET", path).said == "426 update_required") }
        #expect(try await old.push([:]).said == "426 update_required")
    },

    MoveAcceptanceCase("gives up a move once, and leaves the account as it was") { lab async throws in
        let (one, other) = try await lab.ready()
        let (mine, note) = (Mover(one), WireItem())
        try await one.push(note)
        let first = try await mine.start()
        try await mine.put(first.moveId, WireItem())
        #expect(try await mine.givingUp("another").said == "409 move_lost")
        #expect(try await one.ask("DELETE", Mover.path).status == 400)
        let given = try await mine.givingUp(first.moveId)
        #expect(given.status == 204 && given.body.isEmpty)
        #expect(try await mine.givingUp(first.moveId).said == "409 move_lost")
        let vault = try await one.vault()
        #expect(vault["state"] == .string("ready") && vault["generation"] == .integer(1) && vault["move"] == .null)
        #expect(try await other.all() == [note])
        #expect(try await Mover(other).start().moveId != first.moveId)
        #expect(try await Mover(other).list().isEmpty)
    },

    MoveAcceptanceCase("ends a move as the account is emptied, and starts none of nothing") { lab async throws in
        let (one, _) = try await lab.ready()
        let mine = Mover(one)
        let moveId = try await mine.start().moveId
        try await lab.empty(one)
        #expect(try await mine.commit(moveId).said == "409 move_lost")
        #expect(try await mine.listing().status == 404)
        for takeOver in [false, true] { #expect(try await mine.starting(#"{"takeOver":\#(takeOver)}"#).said == "409 vault_changed") }
        let vault = try await one.vault()
        #expect(vault["state"] == .string("empty") && vault["move"] == .null)
    },

    MoveAcceptanceCase("starts none where sealed sync is off") { lab async throws in
        let (one, _) = try await lab.whereOff()
        #expect(try await Mover(one).starting().said == "403 sealed_sync_off")
        #expect(try await one.vault()["move"] == .null)
    },

    MoveAcceptanceCase("takes a copy of twice what the account has, or of its quota") { lab async throws in
        let (one, _) = try await lab.withQuota(2 * mb)
        let mine = Mover(one)
        let moveId = try await mine.start().moveId
        try await mine.put(moveId, WireItem(data: WireItem.bytes(3 * mb / 2)))
        #expect(try await mine.putting(moveId, [WireItem(data: WireItem.bytes(6 * mb / 10))]).said == "507 storage_quota_exceeded")
        #expect(try await mine.putFile(moveId, newId(), bytes: 6 * mb / 10) == 507)
        let list = try await mine.list()
        #expect(list.items.count == 1 && list.blobs.isEmpty)
        try await one.push(WireItem(data: WireItem.bytes(3 * mb / 2)))
        #expect(try await mine.putFile(moveId, newId(), bytes: 12 * mb / 10) == 201)
        #expect(try await mine.putFile(moveId, newId(), bytes: 6 * mb / 10) == 507)
    },
]

@Suite(.lettingGo)
struct FakeMoveTests {
    /// Were the fake server to answer otherwise than the protocol says, the tests of the move would prove nothing.
    @Test(arguments: moveAcceptanceCases) func answersAsTheProtocolSays(_ each: MoveAcceptanceCase) async throws {
        try await each.run(FakeMoveLab())
    }
}
