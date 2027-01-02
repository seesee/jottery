import CryptoKit
import Foundation
import GRDB
import Testing

@testable import Jottery

/// The accounts of real servers that a script has made, in the file that the environment names
/// (task-I4-real.check.ts and task-I4-old.py of the plan). Each is used once.
private actor RealAccounts {
    struct Account: Decodable, Sendable {
        let userId, clientId, apiKey, email, endpoint: String
        var test: TestAccount { TestAccount(endpoint: endpoint, apiKey: apiKey, generation: 1, keyId: ChangeVault.syncKeys.keyId, userId: userId) }
    }
    struct Server: Decodable { let endpoint, db: String }
    struct Setting: Decodable {
        let accountPassword: String
        let on, off, full: Server
        var pairs: [String: [[Account]]]
        /// Those that a released client has used, by what they are for, with two devices each.
        let used: [String: [Account]]
        /// A file with what that client has of `phone`.
        let had: String?
    }

    static let path = ProcessInfo.processInfo.environment["SEALED_MOVES"]
    static let shared = RealAccounts()
    private var setting: Setting?

    func all() throws -> Setting {
        if let setting { return setting }
        let read = try JSONDecoder().decode(Setting.self, from: Data(contentsOf: URL(fileURLWithPath: #require(Self.path))))
        setting = read
        return read
    }

    func pair(_ server: String) throws -> (Account, Account) {
        var all = try all()
        let pair = try #require(all.pairs[server]?.first)
        all.pairs[server]?.removeFirst()
        setting = all
        return (pair[0], pair[1])
    }
}

private struct RealMoveLab: MoveLab {
    let setting: RealAccounts.Setting

    private func two(_ server: String, isReady: Bool) async throws -> (TestDevice, TestDevice) {
        let (one, other) = try await RealAccounts.shared.pair(server)
        let first = TestDevice(one.test)
        if isReady { _ = try await first.putKey("wrapped", replace: false) }
        return (first, TestDevice(other.test))
    }

    func ready() async throws -> (TestDevice, TestDevice) { try await two("on", isReady: true) }
    func legacy() async throws -> (TestDevice, TestDevice) { try await two("on", isReady: false) }
    /// No account there can have a key.
    func whereOff() async throws -> (TestDevice, TestDevice) { try await two("off", isReady: false) }

    func withQuota(_ bytes: Int) async throws -> (TestDevice, TestDevice) {
        let made = try await two("full", isReady: true)
        try await write(to: setting.full) { [id = made.0.account.userId] db in
            try db.execute(sql: "UPDATE users SET storage_quota_mb = ? WHERE id = ?", arguments: [bytes / 1_048_576, id])
        }
        return made
    }

    func empty(_ device: TestDevice) async throws {
        try await asPerson(device, "DELETE", "v1/user/notes", ["currentPassword": .string(setting.accountPassword)])
    }

    /// The first only turns it off.
    func revoke(_ device: TestDevice) async throws {
        let hash = SHA256.hash(data: Data(device.account.apiKey.utf8)).map { String(format: "%02x", $0) }.joined()
        let id = try await text("SELECT id FROM clients WHERE api_key = ?", hash)
        for _ in 0..<2 { try await asPerson(device, "DELETE", "v1/user/devices/\(id)", nil) }
    }

    func beQuiet(_ device: TestDevice, minutes: Int) async throws {
        try await write(to: setting.on) { [id = device.account.userId] db in
            let at = try #require(try String.fetchOne(db, sql: "SELECT active_at FROM vault_moves WHERE user_id = ?", arguments: [id]))
            let then = try #require(Date(iso8601: at)).addingTimeInterval(-Double(minutes * 60))
            try db.execute(sql: "UPDATE vault_moves SET active_at = ? WHERE user_id = ?", arguments: [then.iso8601, id])
        }
    }

    /// As in the user portal.
    private func asPerson(_ device: TestDevice, _ method: String, _ path: String, _ body: [String: JSONValue]?) async throws {
        let email = try await text("SELECT email FROM users WHERE id = ?", device.account.userId)
        let login = try await device.ask("POST", "v1/user/login", JSONEncoder().encode(["email": email, "password": setting.accountPassword]))
        guard case .string(let session)? = login.fields["sessionId"] else { throw CancellationError() }
        var request = URLRequest(url: try #require(URL(string: "\(device.account.endpoint)/api/\(path)")))
        request.httpMethod = method
        request.setValue("Bearer \(session)", forHTTPHeaderField: "Authorization")
        request.setValue("application/json", forHTTPHeaderField: "Content-Type")
        if let body { request.httpBody = try JSONEncoder().encode(body) }
        let (_, response) = try await URLSession.shared.data(for: request)
        try #require((response as? HTTPURLResponse).map { $0.statusCode < 300 } == true)
    }

    private func queue(_ server: RealAccounts.Server) throws -> DatabaseQueue {
        var configuration = Configuration()
        configuration.busyMode = .timeout(5)
        return try DatabaseQueue(path: server.db, configuration: configuration)
    }

    private func write(to server: RealAccounts.Server, _ change: @escaping @Sendable (Database) throws -> Void) async throws {
        try await queue(server).write(change)
    }

    private func text(_ sql: String, _ argument: String) async throws -> String {
        let found = try await queue(setting.on).read { try String.fetchOne($0, sql: sql, arguments: [argument]) }
        return try #require(found)
    }
}

/// The same cases as of the fake server, and whole moves of accounts that the released clients have made and used.
@Suite(.enabled(if: RealAccounts.path != nil), .lettingGo, .serialized)
struct RealMoveTests {
    /// Were a real server to answer otherwise than the fake one, the other tests of the move would prove nothing.
    @Test(arguments: moveAcceptanceCases) func answersAsTheFakeOneDoes(_ each: MoveAcceptanceCase) async throws {
        try await each.run(RealMoveLab(setting: RealAccounts.shared.all()))
    }

    /// All that a person has, and the history.
    private struct Everything: Equatable, Decodable {
        let notes, versions, searches: [String: String]
        let files: [String: String]?
    }

    private func everything(_ device: SealedDevice) async throws -> Everything {
        let (notes, versions, searches) = try device.read { db in
            (
                try NoteRecord.fetchAll(db), try NoteVersionRecord.fetchAll(db),
                try SavedSearchRepository.SavedSearchRecord.fetchAll(db).filter { !$0.deleted }
            )
        }
        var files: [String: String] = [:]
        for ref in notes.flatMap({ SyncService.decodeAttachments($0.attachments) }) { files[ref.id] = try device.fileText(ref) ?? "none" }
        return Everything(
            notes: try Dictionary(uniqueKeysWithValues: notes.map { note in
                let tags = try device.notes.get(id: note.id, key: SealedDevice.key)?.tags ?? []
                let names = SyncService.decodeAttachments(note.attachments).map(\.id)
                return (note.id, "\(try ChangeVault.opened(note.content)) \(tags) \(note.pinned) \(note.archived) \(note.deleted) \(names)")
            }),
            versions: try Dictionary(versions.filter { !$0.versionKey.contains(":local:") }.map {
                ($0.versionKey, try ChangeVault.opened($0.content))
            }) { $1 },
            searches: try Dictionary(uniqueKeysWithValues: searches.map { ($0.id, try ChangeVault.opened($0.name)) }),
            files: files
        )
    }

    private func devices(_ use: String) async throws -> [SealedDevice] {
        let accounts = try await RealAccounts.shared.all().used[use]
        return try #require(accounts).map { account in
            let device = try SealedDevice(as: account.test, joined: false, live: SealedClient.defaultConfiguration)
            try device.isLocked(with: MadeUp.password)
            return device
        }
    }

    @Test("An account that the released app has used is moved with all it has, and then gets another key", arguments: ["moved", "phone"])
    func aUsedAccountIsMovedWhole(_ use: String) async throws {
        // Two scripts make them, one by the web client and one by the iPhone's
        guard try await RealAccounts.shared.all().used[use] != nil else { return }
        let all = try await devices(use)
        let (one, two) = (all[0], all[1])
        _ = try await one.service.sync()
        let before = try await everything(one)
        #expect(before.notes.count > 120 && before.versions.count > 1 && before.searches.count == 1 && before.files?.isEmpty == false)
        if let had = try await RealAccounts.shared.all().had {
            let theirs = try JSONDecoder().decode(Everything.self, from: Data(contentsOf: URL(fileURLWithPath: had)))
            #expect(before.notes == theirs.notes && before.searches == theirs.searches)
            // It keeps the present state of a note in the history too, which the server doesn't have
            let isSame = theirs.versions.allSatisfy { key, text in
                before.versions[key].map { $0 == text } ?? (theirs.notes[String(key.prefix(36))]?.hasPrefix(text) == true)
            }
            #expect(isSame && Set(before.versions.keys).isSubset(of: theirs.versions.keys))
        }
        let mine = try one.note("from the iPhone", files: [one.file("its file")])
        #expect(await one.moves(MoveOptions(purpose: .upgrade, password: MadeUp.password)).said == "done: joined")
        let after = try await everything(one)
        #expect(after.notes.filter { $0.key != mine } == before.notes && after.searches == before.searches)
        for (key, text) in before.versions { #expect(after.versions[key] == text, "\(key)") }

        try await two.joins(with: MadeUp.password)
        #expect(try await everything(two) == after)
        #expect(await two.moves(MoveOptions(purpose: .replaceKey(newPassword: nil), password: MadeUp.password)).said == "done: joined")
        #expect(try await everything(two) == after)
        #expect(try await one.syncing().stop == .needsKey)
        try await one.joins(with: MadeUp.password)
        #expect(try await everything(one) == after)
        #expect(try one.moveRows() == 0 && two.moveRows() == 0)
    }

    @Test("Of two devices that move an account at once, one does, and the other joins it") func twoDevicesMoveAtOnce() async throws {
        let all = try await devices("atOnce")
        for device in all.prefix(2) { _ = try await device.service.sync() }
        let before = try await everything(all[0])
        let options = MoveOptions(purpose: .upgrade, password: MadeUp.password)
        async let first = all[0].moves(options)
        async let second = all[1].moves(options)
        let said = await [first.said, second.said]
        let done = try #require(said.firstIndex(of: "done: joined"), "\(said)")
        let late = all[1 - done]
        #expect(said[1 - done].hasPrefix("inProgress") || said[1 - done].hasPrefix("stopped"), "\(said)")
        let again = await late.moves(options).said
        #expect(again.hasPrefix("stopped"), "\(again)")
        try await late.joins(with: MadeUp.password)
        for device in all.prefix(2) { #expect(try await everything(device) == before) }
        #expect(try late.moveRows() == 0)
    }

    /// Everything that the two people of it do, they do on the screens.
    @MainActor
    @Test("One phone upgrades while another syncs, which then joins; and is asked again after a new key")
    func theWholeWay() async throws {
        let all = try await devices("screens")
        let (one, two) = (try await AccountApp(all[0]), try await AccountApp(all[1]))
        func isOpen(_ dialogue: AccountDialogue, _ app: AccountApp) throws -> ShownScreen {
            app.account.dialogue = dialogue
            return try ShownScreen(OpenDialogue(), app: app.state)
        }
        for app in [one, two] { await app.state.triggerSync() }
        let before = try await everything(one.device)
        #expect(before.notes.count > 120)
        #expect(try await everything(two.device).notes == before.notes)

        // The upgrade, and the other goes on with today's sync until that is refused
        await one.account.look()
        #expect(one.account.topCard?.title == AccountWords(.upgradeTitle))
        let upgrade = try isOpen(.upgrade, one)
        try upgrade.type(MadeUp.password)
        try await upgrade.presses(.upgradeStart)
        await waitUntil { one.account.dialogue == .move }
        let late = try two.device.note("written during the upgrade")
        var syncs = 0
        while one.account.move?.step.isEnd == false {
            await two.state.triggerSync()
            syncs += 1
        }
        await one.isIdle()
        await upgrade.shows(.moveUpgradeDone, .moveUpgradeDoneBody)
        try await upgrade.presses(.close)
        upgrade.close()
        #expect(syncs > 0)

        await two.state.triggerSync()
        await two.account.look()
        #expect(two.account.topCard?.title == AccountWords(.joinTitle))
        let join = try isOpen(.password, two)
        try join.type(MadeUp.thirdPassword)
        try await join.presses(.carryOn)
        await waitUntil { join.says(.joinWrong) }
        try join.type(MadeUp.password)
        try await join.presses(.carryOn)
        await waitUntil { join.says(.joinDone) }
        try await join.presses(.close)
        join.close()
        for app in [two, one, two] { _ = try await app.device.synced() }
        let after = try await everything(one.device)
        #expect(after.notes[late] != nil && after.notes.filter { $0.key != late } == before.notes)
        #expect(try await everything(two.device) == after)

        // The new key, with a new password
        await one.account.look()
        let replace = try isOpen(.replaceKey, one)
        try replace.type(MadeUp.password)
        try await replace.presses(.replaceCheck)
        await waitUntil { replace.says(.replaceKeep) }
        try replace.press(try #require(replace.buttons.first { $0.contains(L.account(.replaceKeep)) }))
        try await replace.presses(.replaceStart)
        await waitUntil { one.account.dialogue == .move }
        await one.isIdle()
        await replace.shows(.moveReplaceDone, .replaceOpenDevices)
        try await replace.presses(.close)
        replace.close()

        try two.device.edit(late, "changed before it heard of the new key")
        await two.state.triggerSync()
        await two.account.look()
        #expect(two.account.topCard?.title == AccountWords(.joinTitle))
        let again = try isOpen(.password, two)
        try again.type(MadeUp.password)
        try await again.presses(.carryOn)
        await waitUntil { again.says(.joinDone) }
        try await again.presses(.close)
        again.close()
        for app in [two, one] { _ = try await app.device.synced() }
        #expect(try one.device.text(late) == "changed before it heard of the new key")
        #expect(try await everything(one.device) == everything(two.device))
        #expect(one.account.topCard == nil && two.account.topCard == nil)
    }

    @Test("A move that is given up leaves the account as it was, and a later one moves all of it") func aMoveIsGivenUp() async throws {
        let all = try await devices("givenUp")
        let device = all[0]
        _ = try await device.service.sync()
        let before = try await everything(device)
        var options = MoveOptions(purpose: .upgrade, password: MadeUp.password)
        options.onProgress = { [service = device.service] _ in Task { await service.stopMove() } }
        let stopped = await device.moves(options).said
        #expect(stopped == "stopped: cancelled")
        let moveId = try #require(try device.moveRecord?.moveId)
        #expect(await device.service.giveUpMove(moveId).said == "gaveUp")
        let id = try all[1].note("version 1 goes on")
        _ = try await all[1].service.sync()
        #expect(await device.moves(MoveOptions(purpose: .upgrade, password: MadeUp.password)).said == "done: joined")
        let after = try await everything(device)
        #expect(after.notes.filter { $0.key != id } == before.notes && after.notes[id] != nil)
    }
}
