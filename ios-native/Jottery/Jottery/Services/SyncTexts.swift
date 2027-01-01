import Foundation

/// Why the sync of an account, joining it or moving it has stopped, as the person is told. Each has a title and a text
/// in the String Catalog, as `accountSync.stop.<name>`; several of the engine's reasons that mean the same to a person
/// share one. The `init`s leave nothing out, so a new reason of the engine doesn't compile before it has one here.
enum StopReason: String, CaseIterable, Sendable {
    // The account isn't what this device joined
    case restored, needsKey, needsUpgrade, emptied, noKeyYet, moving, left
    // The server doesn't let this device in, or doesn't sync
    case oldServer, revoked, disabled, switchedOff, updateApp, overQuota
    // Try again
    case busy, timedOut, offline, serverError, unreadableReply, replyTooLarge, alreadySyncing
    // On this device
    case insecure, badAddress, locked, cancelled, failed
    // Of joining and moving
    case unknownUser, unreadableKey, alreadyMoved, noKey, foreignKey, noGenerationLeft, keepsChanging, copyIncomplete
    case tooMuchLeft, notCommitted

    init(_ stop: SealedSyncStop) {
        self = switch stop {
        case .lowerGeneration: .restored
        case .needsKey: .needsKey
        case .needsUpgrade: .needsUpgrade
        case .serverEmpty: .emptied
        case .moving: .moving
        case .oldServer: .oldServer
        case .revoked: .revoked
        case .disabled: .disabled
        case .switchedOff: .switchedOff
        case .overQuota: .overQuota
        case .busy: .busy
        case .timedOut: .timedOut
        case .offline, .connectionLost: .offline
        case .serverFault: .serverError
        case .unreadableReply: .unreadableReply
        case .replyTooLarge: .replyTooLarge
        case .insecureConnection: .insecure
        case .badAddress: .badAddress
        case .locked: .locked
        case .left: .left
        case .cancelled: .cancelled
        }
    }

    init(_ stop: SealedJoinStop) {
        self = switch stop {
        case .sync(let stop): StopReason(stop)
        case .newAccount: .noKeyYet
        case .unknownUser: .unknownUser
        case .unreadableKey: .unreadableKey
        case .failed: .failed
        }
    }

    init(_ stop: MoveStop) {
        self = switch stop {
        case .sync(let stop): StopReason(stop)
        case .newAccount: .noKeyYet
        case .unknownUser: .unknownUser
        case .unreadableKey: .unreadableKey
        case .alreadyMoved: .alreadyMoved
        case .noKey: .noKey
        case .foreignKey: .foreignKey
        case .noGenerationLeft: .noGenerationLeft
        case .keepsChanging: .keepsChanging
        case .copyIncomplete: .copyIncomplete
        case .tooMuchLeft: .tooMuchLeft
        case .notCommitted: .notCommitted
        case .failed: .failed
        }
    }

    /// An error that nobody thought of is a fault of this app's.
    init(_ error: any Error) { self = SealedSyncStop(error).map(StopReason.init) ?? .failed }

    var title: AccountText { text("title") }
    /// That the notes are safe here goes with each, as `AccountText.safe`.
    var body: AccountText { text("body") }

    private func text(_ part: String) -> AccountText { AccountText(rawValue: "stop.\(rawValue).\(part)") ?? .stopFailedTitle }
}

/// Why this vault's password isn't the account's. What is stored says which (`AccountNotes`).
enum PasswordCase: String, CaseIterable, Codable, Sendable {
    /// Another device has given the account another one.
    case changedElsewhere
    /// What the server has doesn't open with it. Nobody can say why.
    case cannotOpen
    /// What the server has is no key that any password opens.
    case damaged

    var title: AccountText {
        switch self {
        case .changedElsewhere: .passwordDiffersTitle
        case .cannotOpen: .passwordCannotOpenTitle
        case .damaged: .passwordDamagedTitle
        }
    }

    var body: AccountText {
        switch self {
        case .changedElsewhere: .passwordDiffers
        case .cannotOpen: .passwordCannotOpen
        case .damaged: .passwordDamaged
        }
    }
}

extension MoveItem.Reason {
    var text: AccountText {
        switch self {
        case .unreadable: .leftReasonUnreadable
        case .badId: .leftReasonBadId
        case .badDate: .leftReasonBadDate
        case .tooLarge: .leftReasonTooLarge
        case .refused: .leftReasonRefused
        }
    }
}

extension HeldBackItem {
    /// Besides these, `reason` can be the name of a field that can't be written down.
    var text: AccountText {
        switch reason {
        case Self.tooLarge: .healthHeldTooLarge
        case Self.badRequest: .healthHeldRefused
        case Self.unreadable: .healthHeldUnreadable
        case Self.connectionLost: .healthHeldCutOff
        case Self.overQuota: .stopOverQuotaTitle
        default: .healthHeldValue
        }
    }
}

extension UnverifiedItem {
    /// The rest are all ways of not opening as what it says it is.
    var text: AccountText {
        switch reason {
        case "noHead": .healthUnverifiedMissing
        case "contradiction": .healthUnverifiedContradiction
        default: .healthUnverifiedUnreadable
        }
    }
}
