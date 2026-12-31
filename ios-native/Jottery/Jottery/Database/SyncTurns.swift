import Foundation
import os

/// What has to be known of the syncs on one vault, whichever service they run in: the app lets go of
/// one that is still waiting for an answer, and may have the next one by the time it comes.
final class SyncTurns: Sendable {
    private struct State {
        var version1 = 0
        var connection = 0
    }

    private let state = OSAllocatedUnfairLock(initialState: State())

    /// Whether anything runs that stores what version 1 of the protocol answers.
    var isVersion1Running: Bool { state.withLock { $0.version1 > 0 } }

    func beginVersion1() { state.withLock { $0.version1 += 1 } }
    func endVersion1() { state.withLock { $0.version1 -= 1 } }

    /// Which connection to an account this is, for as long as the app runs. The same account is
    /// another one once this device has left it and come back.
    var connection: Int { state.withLock { $0.connection } }

    func changeConnection() { state.withLock { $0.connection += 1 } }
}

/// A sync is running that this can't be done beside. It can be asked for again.
struct SyncIsRunning: Error {}
