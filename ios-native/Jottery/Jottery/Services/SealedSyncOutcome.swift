import Foundation

/// Why a sync of a sealed account ended before it was done. Each needs its own answer from the
/// user, or none; until there are texts for those, `errorDescription` is the nearest there is.
enum SealedSyncStop: Error, Equatable, Sendable {
    // The account isn't what this device joined

    /// The server is behind this device: it was put back to before a move.
    case lowerGeneration
    /// Another device changed the key.
    case needsKey
    /// The server only has notes from before sealed sync.
    case needsUpgrade
    case serverEmpty
    /// Another device is moving the account, or just has. Try again.
    case moving

    // The server doesn't let this device in, or doesn't sync

    case oldServer
    case revoked
    case disabled
    case switchedOff

    /// It can't take what is sent. The pull was still made.
    case overQuota

    // Try again

    case busy(retryAfter: TimeInterval)
    case timedOut(retryAfter: TimeInterval?)
    case offline
    case connectionLost
    case serverFault
    case unreadableReply
    case replyTooLarge

    // On this device

    case insecureConnection
    case badAddress
    /// The app is locked, or this service was let go for another.
    case locked
    /// The device left the account, or joined it anew.
    case left
    case cancelled
}

extension SealedSyncStop {
    /// What an account that isn't as this device joined it is to a sync. That of one that is as it was makes no sense.
    init(_ situation: SealedJoinRules.Situation) {
        self = switch situation {
        case .oldServer: .oldServer
        case .lowerGeneration: .lowerGeneration
        case .needsUpgrade: .needsUpgrade
        case .serverEmpty, .newAccount: .serverEmpty
        case .committed, .needsKey: .needsKey
        case .current: .unreadableReply
        }
    }

    /// Nil for an error that isn't known, which is a fault of this client's.
    init?(_ error: any Error) {
        if let stop = error as? SealedSyncStop {
            self = stop
            return
        }
        guard let error = error as? SealedSyncError else { return nil }
        self = switch error {
        case .vaultChanged, .keyChanged, .moveInProgress, .moveLost, .copyChanged, .copyIncomplete: .moving
        case .storageQuotaExceeded: .overQuota
        case .sealedSyncOff: .switchedOff
        case .oldServer: .oldServer
        case .revoked: .revoked
        case .disabled: .disabled
        // Where no item can be to blame, the server makes no sense
        case .badRequest, .notSendable, .notFound, .tooLarge, .unexpected, .unreadableReply, .unverifiedFile:
            .unreadableReply
        case .busy(let wait): .busy(retryAfter: wait)
        case .timedOut(let wait): .timedOut(retryAfter: wait)
        case .offline: .offline
        case .connectionLost: .connectionLost
        case .insecureConnection: .insecureConnection
        case .serverFault: .serverFault
        case .replyTooLarge: .replyTooLarge
        case .cancelled: .cancelled
        case .badAddress: .badAddress
        }
    }

    /// Whether it says nothing about the account or this device, but only about one request, or the
    /// moment. The sync then goes on with what doesn't depend on that request.
    var isPassing: Bool {
        switch self {
        case .busy, .timedOut, .connectionLost, .serverFault, .unreadableReply, .replyTooLarge: true
        case .lowerGeneration, .needsKey, .needsUpgrade, .serverEmpty, .moving, .oldServer, .revoked, .disabled, .switchedOff,
             .overQuota, .offline, .insecureConnection, .badAddress, .locked, .left, .cancelled: false
        }
    }

    /// How long the server asked for it to be left alone, if it did.
    var requestedWait: TimeInterval? {
        switch self {
        case .busy(let wait): wait
        case .timedOut(let wait): wait
        default: nil
        }
    }
}

extension SealedSyncStop: LocalizedError {
    var errorDescription: String? {
        switch self {
        case .needsKey, .moving: L.syncErrorKeyChanged
        case .revoked: L.syncErrorUnauthorised
        case .disabled: L.syncErrorAccountDisabled
        case .overQuota: L.syncErrorStorageFull
        case .busy(let wait): SyncClientError.serverBusy(retryAfter: wait).errorDescription
        case .timedOut: L.syncErrorTimedOut
        case .offline: URLError(.notConnectedToInternet).localizedDescription
        case .connectionLost: URLError(.networkConnectionLost).localizedDescription
        case .insecureConnection: URLError(.secureConnectionFailed).localizedDescription
        case .cancelled, .locked, .left: URLError(.cancelled).localizedDescription
        case .lowerGeneration, .needsUpgrade, .serverEmpty, .oldServer, .switchedOff, .serverFault,
             .unreadableReply, .replyTooLarge, .badAddress:
            L.syncErrorInvalidResponse
        }
    }
}

/// What came of one sync of a sealed account. It says no more of an item than its kind, its id
/// and what is wrong, so it can be logged.
struct SealedSyncOutcome: Sendable {
    /// Nil if it got to the end, or failed for something that isn't known: see `failure`. If only a
    /// part of it couldn't be done, that is told here too.
    var stop: SealedSyncStop?
    var failure: (any Error)?
    /// What became of a wrapped key that the server was owed for a change of the notes password. If it
    /// couldn't be sent, it still is.
    var keySending = SealedVaultService.KeySending.nothingOwed
    /// Whether everything that the server had was pulled, whatever became of the rest.
    var hasPulled = false
    /// How long the server asked to be left alone, though `stop` may name something else.
    var requestedWait: TimeInterval?
    /// Items that the server took, and that were stored here.
    var pushed = 0
    var pulled = 0
    var changes = SyncChanges()
    /// Notes this sync put into a conflict, or whose conflict has another server's side now.
    var conflictNoteIds: Set<String> = []
    /// Notes that the server had taken as they were here, and then had no trace of. This device's
    /// side is in their history, or the note in the bin.
    var lostByServer: Set<String> = []
    /// Everything that is known not to be in step, from earlier syncs too.
    var unverified: [UnverifiedItem] = []
    var heldBack: [HeldBackItem] = []
    /// How many more there are than `unverified` has: only so many are kept.
    var unrecorded = 0
    /// Entries of a page that were no items, and had no name to be recorded under.
    var nameless = 0
    /// By note: the files that neither this device nor the server has.
    var lackingFiles: [String: [String]] = [:]
    /// Nil if no page was pulled.
    var inboxCount: Int?

    var error: (any Error)? { stop ?? failure }
}
