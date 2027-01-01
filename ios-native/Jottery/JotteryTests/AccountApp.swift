import Foundation
import GRDB
import Testing

@testable import Jottery

/// The app on a device that syncs with the fake server, as its screens use it.
@MainActor
struct AccountApp {
    let state: AppState
    let device: SealedDevice
    let background = Background()
    var account: SyncedAccount { state.account }

    /// What iOS does: it gives time, and wants it back when `runsOut`.
    @MainActor
    final class Background {
        private(set) var held: [Int: @MainActor () -> Void] = [:]
        private var count = 0

        func hold(_ isOver: @escaping @MainActor () -> Void) -> @MainActor () -> Void {
            count += 1
            let id = count
            held[id] = isOver
            return { [self] in held[id] = nil }
        }

        func runsOut() { held.values.forEach { $0() } }
    }

    /// Unlocked, and nothing has been asked of the server yet.
    init(_ device: SealedDevice) async throws {
        self.device = device
        state = try await TypingApp.app(on: device)
        state.settings.syncEnabled = true
        state.settings.syncEndpoint = device.account.endpoint
        state.syncEnabled = true
        state.syncClient = SyncClient(
            endpoint: device.account.endpoint, apiKey: device.account.apiKey, configuration: device.server.configuration
        )
        state.autoSyncPause = { _ in try? await Task.sleep(for: .seconds(1_000)) }
        account.pause = { _ in await Task.yield() }
        account.holdBackgroundTime = background.hold
        await state.follow(device.service)
    }

    /// Closed, and opened again.
    func reopened() async throws -> AccountApp {
        await state.syncService?.stop()
        account.forget()
        return try await AccountApp(device.reopened())
    }

    /// Nothing of a move runs any more, what follows its end included.
    func isIdle() async {
        await account.moving?.value
    }

    var requests: [String] { device.server.requests.map(\.step) }
}

extension MoveView.Step {
    /// In a word or two, to compare.
    var said: String {
        switch self {
        case .running(let running): "running" + (running.isStopping ? ", stopping" : "") + (running.hasPaused ? ", paused" : "")
        case .password(let whose, let wasWrong): "password: \(whose)" + (wasWrong ? ", wrong" : "")
        case .agree(let items, let fresh): "agree: \(items.count)" + (fresh.map { ", \($0.count) new" } ?? "")
        case .elsewhere(let mover, let canTakeOver): "elsewhere: \(mover.device ?? "-")" + (canTakeOver ? ", can take over" : "")
        case .lost(let mover): "lost: \(mover.device ?? "-")"
        case .stopped(let stopped):
            "stopped: \(stopped.reason), \(stopped.known)" + (stopped.wasGivingUp ? ", giving up" : "")
        case .givingUp: "giving up"
        case .gaveUp: "gave up"
        case .done(let done):
            "done" + (done.leftBehind > 0 ? ", \(done.leftBehind) left" : "") + (done.passwordDiffers ? ", password differs" : "")
        }
    }
}

extension SyncedAccount {
    var moveSaid: String { move.map { $0.step.said + ($0.passwordChanged ? ", password changed" : "") } ?? "-" }
}

extension TestVaults {
    /// Of every table, to find out whether anything was stored.
    static func everyRow(_ db: DatabaseManager) throws -> [String: [Row]] {
        try db.dbPool.read { db in
            let tables = try String.fetchAll(db, sql: "SELECT name FROM sqlite_master WHERE type = 'table'")
            return try Dictionary(uniqueKeysWithValues: tables.map { ($0, try Row.fetchAll(db, sql: "SELECT * FROM \($0)")) })
        }
    }
}

extension SealedDevice {
    private typealias Quick = MadeUp.Quick

    /// In an account that opens with `password`, with a vault that opens with `own`.
    static func inside(own: String = Quick.password, account password: String = Quick.password) throws -> SealedDevice {
        let device = try SealedDevice()
        try device.isLocked(with: own)
        try device.accountOpens(with: password)
        return device
    }

    /// Connected to an account that another device has sealed.
    static func outside(own: String = Quick.password, account password: String = Quick.password) throws -> SealedDevice {
        let device = try SealedDevice.before(vaultsPassword: own)
        try device.accountOpens(with: password)
        try device.plant(ID(1), "from the account", chain: [SealedDevice.hash("one")])
        return device
    }
}
