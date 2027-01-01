import Foundation

/// Every text about the key of a synced account: upgrading, joining, replacing it, and what stands in the way.
///
/// The web client has the same ones, under the same names and in the same words. Each value is the name of a text in the
/// String Catalog, without its `accountSync.`; a test compares the two, so that no screen can show a name instead.
enum AccountText: String, CaseIterable, Sendable {
// The keys, from here
    case safe, notesPassword, carryOn, later, openSettings, close
    case upgradeTitle = "upgrade.title", upgradeBody = "upgrade.body", upgradeOldVersion = "upgrade.oldVersion",
        upgradeAmount = "upgrade.amount", upgradeStart = "upgrade.start", upgradeNeverSynced = "upgrade.neverSynced",
        upgradeStopHere = "upgrade.stopHere", upgradeGoAhead = "upgrade.goAhead", upgradeRefused = "upgrade.refused",
        upgradeBegunOn = "upgrade.begunOn", upgradeBegun = "upgrade.begun"
    case joinTitle = "join.title", joinUpgraded = "join.upgraded", joinReplaced = "join.replaced", joinOwn = "join.own",
        joinNewPassword = "join.newPassword", joinGettingTitle = "join.gettingTitle", joinWorking = "join.working",
        joinWrong = "join.wrong", joinWrongHere = "join.wrongHere", joinAlmost = "join.almost", joinGoesOn = "join.goesOn",
        joinDone = "join.done", joinDoneDiffers = "join.doneDiffers", joinUnknown = "join.unknown",
        joinUseOwnHint = "join.useOwnHint", joinDevicePassword = "join.devicePassword", joinUseOwn = "join.useOwn",
        joinEnter = "join.enter", joinGivingOwn = "join.givingOwn", joinDamaged = "join.damaged"
    case passwordDiffersTitle = "password.differsTitle", passwordDiffers = "password.differs",
        passwordCannotOpenTitle = "password.cannotOpenTitle", passwordCannotOpen = "password.cannotOpen",
        passwordDamagedTitle = "password.damagedTitle", passwordDamaged = "password.damaged",
        passwordFixHint = "password.fixHint", passwordFixed = "password.fixed", passwordOwed = "password.owed",
        passwordTakesOver = "password.takesOver", passwordLimits = "password.limits",
        passwordLimitsReplace = "password.limitsReplace", passwordOwedTitle = "password.owedTitle"
    case emptiedTitle = "emptied.title", emptiedBody = "emptied.body", emptiedKeepPaused = "emptied.keepPaused",
        emptiedUpload = "emptied.upload", emptiedPassword = "emptied.password", emptiedPaused = "emptied.paused",
        emptiedWorking = "emptied.working"
    case moveUpgradeTitle = "move.upgradeTitle", moveReplaceTitle = "move.replaceTitle", moveStarting = "move.starting",
        moveRead = "move.read", moveReadOf = "move.readOf", moveSent = "move.sent", moveFiles = "move.files",
        moveKeepOpen = "move.keepOpen", moveStopHint = "move.stopHint", moveWaiting = "move.waiting",
        moveRetrying = "move.retrying", moveBackground = "move.background", moveShow = "move.show", moveStop = "move.stop",
        moveStopping = "move.stopping", moveWaits = "move.waits", moveUnfinishedUpgrade = "move.unfinishedUpgrade",
        moveUnfinishedReplace = "move.unfinishedReplace", moveUnfinished = "move.unfinished", moveGiveUp = "move.giveUp",
        moveGiveUpHint = "move.giveUpHint", moveGaveUp = "move.gaveUp", moveMayBeDone = "move.mayBeDone",
        moveStopped = "move.stopped", moveRoomUsed = "move.roomUsed", moveUpgradeDone = "move.upgradeDone",
        moveUpgradeDoneBody = "move.upgradeDoneBody", moveReplaceDone = "move.replaceDone",
        moveReplaceDoneBody = "move.replaceDoneBody", moveLeftBehind = "move.leftBehind", moveOldCopies = "move.oldCopies",
        moveAccountPassword = "move.accountPassword", moveVaultPassword = "move.vaultPassword",
        movePasswordTitle = "move.passwordTitle", moveProgress = "move.progress", moveSwitched = "move.switched",
        moveUncertainTitle = "move.uncertainTitle", moveUncertain = "move.uncertain", moveGiveUpTitle = "move.giveUpTitle",
        moveGivingUp = "move.givingUp", moveNotGivenUp = "move.notGivenUp", movePasswordChanged = "move.passwordChanged",
        movePauses = "move.pauses", moveGoesOn = "move.goesOn"
    case leftTitle = "left.title", leftIntro = "left.intro", leftGrown = "left.grown", leftNew = "left.new",
        leftHere = "left.here", leftCopy = "left.copy", leftCopyHint = "left.copyHint", leftOldOnly = "left.oldOnly",
        leftOldOnlyHint = "left.oldOnlyHint", leftLost = "left.lost", leftLostHint = "left.lostHint", leftGone = "left.gone",
        leftKeepCopies = "left.keepCopies", leftAgree = "left.agree", leftAgreeCopies = "left.agreeCopies",
        leftNotNow = "left.notNow", leftUntitled = "left.untitled", leftEarlier = "left.earlier", leftCopied = "left.copied",
        leftReasonUnreadable = "left.reason.unreadable", leftReasonBadId = "left.reason.badId",
        leftReasonBadDate = "left.reason.badDate", leftReasonTooLarge = "left.reason.tooLarge",
        leftReasonRefused = "left.reason.refused"
    case elsewhereTitle = "elsewhere.title", elsewhereBody = "elsewhere.body", elsewhereUnnamed = "elsewhere.unnamed",
        elsewhereWait = "elsewhere.wait", elsewhereTakeOver = "elsewhere.takeOver",
        elsewhereTakeOverHint = "elsewhere.takeOverHint", elsewhereLostTitle = "elsewhere.lostTitle",
        elsewhereLost = "elsewhere.lost", elsewhereLastSeen = "elsewhere.lastSeen", elsewherePassword = "elsewhere.password",
        elsewhereAnotherDevice = "elsewhere.anotherDevice"
    case replaceTitle = "replace.title", replaceWhat = "replace.what", replaceLimits = "replace.limits",
        replaceDevices = "replace.devices", replaceOpenDevices = "replace.openDevices", replaceCurrent = "replace.current",
        replaceCheck = "replace.check", replaceChoose = "replace.choose", replaceKeep = "replace.keep",
        replaceKeepHint = "replace.keepHint", replaceChange = "replace.change", replaceChangeHint = "replace.changeHint",
        replaceStart = "replace.start", replaceAmount = "replace.amount"
    case attentionTitle = "attention.title", attentionCount = "attention.count", attentionShow = "attention.show"
    case noteUnsent = "note.unsent", noteSettle = "note.settle"
    case conflictDeleted = "conflict.deleted", conflictAcceptDeletion = "conflict.acceptDeletion",
        conflictChanged = "conflict.changed", conflictOver = "conflict.over"
    case healthUnverifiedTitle = "health.unverifiedTitle", healthUnverifiedHint = "health.unverifiedHint",
        healthFetchAgain = "health.fetchAgain", healthReplace = "health.replace", healthReplaceTitle = "health.replaceTitle",
        healthReplaceMessage = "health.replaceMessage", healthFetched = "health.fetched",
        healthNotOnServer = "health.notOnServer", healthReplaced = "health.replaced", healthNoCopy = "health.noCopy",
        healthHeldTitle = "health.heldTitle", healthHeldHint = "health.heldHint", healthLostTitle = "health.lostTitle",
        healthLostHint = "health.lostHint", healthMore = "health.more", healthHeldTooLarge = "health.held.tooLarge",
        healthHeldRefused = "health.held.refused", healthHeldUnreadable = "health.held.unreadable",
        healthHeldValue = "health.held.value", healthUnverifiedUnreadable = "health.unverified.unreadable",
        healthUnverifiedContradiction = "health.unverified.contradiction",
        healthUnverifiedMissing = "health.unverified.missing", healthNotFetched = "health.notFetched",
        healthHeldCutOff = "health.held.cutOff"
    case stopRestoredTitle = "stop.restored.title", stopRestoredBody = "stop.restored.body",
        stopNeedsKeyTitle = "stop.needsKey.title", stopNeedsKeyBody = "stop.needsKey.body",
        stopNeedsUpgradeTitle = "stop.needsUpgrade.title", stopNeedsUpgradeBody = "stop.needsUpgrade.body",
        stopEmptiedTitle = "stop.emptied.title", stopEmptiedBody = "stop.emptied.body",
        stopNoKeyYetTitle = "stop.noKeyYet.title", stopNoKeyYetBody = "stop.noKeyYet.body",
        stopOldServerTitle = "stop.oldServer.title", stopOldServerBody = "stop.oldServer.body",
        stopRevokedTitle = "stop.revoked.title", stopRevokedBody = "stop.revoked.body",
        stopDisabledTitle = "stop.disabled.title", stopDisabledBody = "stop.disabled.body",
        stopSwitchedOffTitle = "stop.switchedOff.title", stopSwitchedOffBody = "stop.switchedOff.body",
        stopUpdateAppTitle = "stop.updateApp.title", stopUpdateAppBody = "stop.updateApp.body",
        stopMovingTitle = "stop.moving.title", stopMovingBody = "stop.moving.body",
        stopOverQuotaTitle = "stop.overQuota.title", stopOverQuotaBody = "stop.overQuota.body",
        stopBusyTitle = "stop.busy.title", stopBusyBody = "stop.busy.body", stopOfflineTitle = "stop.offline.title",
        stopOfflineBody = "stop.offline.body", stopTimedOutTitle = "stop.timedOut.title",
        stopTimedOutBody = "stop.timedOut.body", stopServerErrorTitle = "stop.serverError.title",
        stopServerErrorBody = "stop.serverError.body", stopUnreadableReplyTitle = "stop.unreadableReply.title",
        stopUnreadableReplyBody = "stop.unreadableReply.body", stopReplyTooLargeTitle = "stop.replyTooLarge.title",
        stopReplyTooLargeBody = "stop.replyTooLarge.body", stopLockedTitle = "stop.locked.title",
        stopLockedBody = "stop.locked.body", stopCancelledTitle = "stop.cancelled.title",
        stopCancelledBody = "stop.cancelled.body", stopLeftTitle = "stop.left.title", stopLeftBody = "stop.left.body",
        stopAlreadySyncingTitle = "stop.alreadySyncing.title", stopAlreadySyncingBody = "stop.alreadySyncing.body",
        stopFailedTitle = "stop.failed.title", stopFailedBody = "stop.failed.body",
        stopUnknownUserTitle = "stop.unknownUser.title", stopUnknownUserBody = "stop.unknownUser.body",
        stopUnreadableKeyTitle = "stop.unreadableKey.title", stopUnreadableKeyBody = "stop.unreadableKey.body",
        stopAlreadyMovedTitle = "stop.alreadyMoved.title", stopAlreadyMovedBody = "stop.alreadyMoved.body",
        stopNoKeyTitle = "stop.noKey.title", stopNoKeyBody = "stop.noKey.body", stopForeignKeyTitle = "stop.foreignKey.title",
        stopForeignKeyBody = "stop.foreignKey.body", stopNoGenerationLeftTitle = "stop.noGenerationLeft.title",
        stopNoGenerationLeftBody = "stop.noGenerationLeft.body", stopKeepsChangingTitle = "stop.keepsChanging.title",
        stopKeepsChangingBody = "stop.keepsChanging.body", stopCopyIncompleteTitle = "stop.copyIncomplete.title",
        stopCopyIncompleteBody = "stop.copyIncomplete.body", stopTooMuchLeftTitle = "stop.tooMuchLeft.title",
        stopTooMuchLeftBody = "stop.tooMuchLeft.body", stopNotCommittedTitle = "stop.notCommitted.title",
        stopNotCommittedBody = "stop.notCommitted.body", stopRestoredBefore = "stop.restoredBefore",
        stopInsecureTitle = "stop.insecure.title", stopInsecureBody = "stop.insecure.body",
        stopBadAddressTitle = "stop.badAddress.title", stopBadAddressBody = "stop.badAddress.body"
    case kindNote = "kind.note", kindVersion = "kind.version", kindSearch = "kind.search", kindFile = "kind.file"
    case lateHistory = "late.history"
    // to here

    var key: String { "accountSync.\(rawValue)" }
}

extension L {
    static func account(_ text: AccountText, _ arguments: any CVarArg...) -> String { account(text, arguments: arguments) }

    static func account(_ text: AccountText, arguments: [any CVarArg]) -> String {
        let found = Bundle.main.localizedString(forKey: text.key, value: nil, table: nil)
        return arguments.isEmpty ? found : String(format: found, locale: .current, arguments: arguments)
    }
}
