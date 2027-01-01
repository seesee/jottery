import Foundation
import Testing

@testable import Jottery

/// Which card is shown where, as a table.
struct AccountCardTests {
    private typealias State = AccountCard.State
    private typealias Asked = AccountNeed.Asked

    /// The title, with the buttons behind it, for a word each.
    private static func said(_ state: State, _ place: AccountCard.Place) -> [String] {
        AccountCard.cards(for: state, in: place).map { card in
            ([card.title.text.rawValue] + card.buttons.map(\.label.rawValue)).joined(separator: " | ")
        }
    }

    private static let upgrade = AccountNeed.upgrade(.init(isNew: true, neverSynced: false))
    private static let offered = AccountNeed.upgrade(.init(isNew: false, neverSynced: false))
    private static let asked = AccountNeed.password(Asked(why: .replaced, isIn: true, hasOwnKey: false))
    private static let running = MoveView(kind: .upgrade, step: .running(.init()))
    private static func stopped(_ known: MoveView.Stopped.Known, of kind: MoveKind = .upgrade) -> MoveView {
        MoveView(kind: kind, step: .stopped(.init(reason: .offline, known: known)))
    }

    private struct Case {
        let state: State
        let top, settings: [String]
    }

    private static let cases: [Case] = [
        Case(state: State(), top: [], settings: []),
        Case(state: State(need: upgrade), top: ["upgrade.title | later | upgrade.start"], settings: ["upgrade.title | upgrade.start"]),
        Case(state: State(need: offered), top: [], settings: ["upgrade.title | upgrade.start"]),
        // Nothing syncs any more until they do, so it can't be put off
        Case(state: State(need: offered, stopped: .updateApp), top: ["upgrade.title | upgrade.start"], settings: ["upgrade.title | upgrade.start"]),
        Case(state: State(need: .unfinished(.replaceKey, mayBeDone: false)),
             top: ["move.unfinishedReplace | carryOn"], settings: ["move.unfinishedReplace | carryOn"]),
        // It isn't said that it isn't finished
        Case(state: State(need: .unfinished(.upgrade, mayBeDone: true)),
             top: ["move.uncertainTitle | carryOn"], settings: ["move.uncertainTitle | carryOn"]),
        // Hidden, a move that waits says what isn't finished, and not only what was in its way
        Case(state: State(move: stopped(.isKept), need: .unfinished(.upgrade, mayBeDone: false)),
             top: ["move.unfinishedUpgrade | move.show"], settings: ["move.unfinishedUpgrade | move.show"]),
        Case(state: State(move: stopped(.isKept, of: .replaceKey)), top: ["move.unfinishedReplace | move.show"],
             settings: ["move.unfinishedReplace | move.show"]),
        Case(state: State(move: stopped(.mayBeDone)), top: ["move.uncertainTitle | move.show"], settings: ["move.uncertainTitle | move.show"]),
        Case(state: State(move: stopped(.nothing)), top: ["stop.offline.title | move.show"], settings: ["stop.offline.title | move.show"]),
        // The sync that stopped over it says no more than the question
        Case(state: State(need: asked, stopped: .needsKey), top: ["join.title | join.enter"], settings: ["join.title | join.enter"]),
        Case(state: State(need: .emptied(isPaused: false), stopped: .emptied), top: ["emptied.title | emptied.keepPaused | emptied.upload"],
             settings: ["emptied.title | emptied.keepPaused | emptied.upload"]),
        Case(state: State(need: .emptied(isPaused: true), stopped: .emptied), top: [], settings: ["emptied.title | emptied.upload"]),
        Case(state: State(need: .behind(canDelete: true)), top: ["stop.restored.title | openSettings"], settings: ["stop.restored.title"]),
        Case(state: State(need: .oldServer), top: [], settings: ["stop.oldServer.title"]),
        // A move says more than what is needed besides
        Case(state: State(move: running, need: asked, stopped: .needsKey, isPasswordOwed: true), top: ["move.upgradeTitle | move.show"],
             settings: ["move.upgradeTitle | move.show", "password.owedTitle"]),
        Case(state: State(joining: .running(nil), need: asked, passwordCase: .changedElsewhere), top: ["join.gettingTitle | move.show"],
             settings: ["join.gettingTitle | move.show"]),
        Case(state: State(joining: .ended(isJoined: true, .joinDone), outOfStep: 2), top: ["join.done | close"],
             settings: ["join.done | close", "attention.title | attention.show"]),
        // What passes by itself isn't put on the list
        Case(state: State(stopped: .offline, outOfStep: 1), top: [], settings: ["stop.offline.title"]),
        Case(state: State(stopped: .overQuota), top: ["stop.overQuota.title | close | openSettings"], settings: ["stop.overQuota.title"]),
        Case(state: State(stopped: .cancelled), top: [], settings: []),
        Case(state: State(passwordCase: .damaged, isPasswordOwed: true, outOfStep: 1), top: [],
             settings: ["password.damagedTitle | join.useOwn", "password.owedTitle", "attention.title | attention.show"]),
    ]

    @Test("Each state of the account has the cards that it should, at the top one at most") func everyState() {
        for (number, one) in Self.cases.enumerated() {
            #expect(Self.said(one.state, .top) == one.top, "case \(number)")
            #expect(Self.said(one.state, .settings) == one.settings, "case \(number)")
        }
    }

    @Test("Nobody has to look for why nothing syncs", arguments: StopReason.allCases) func everyStop(reason: StopReason) {
        let settings = Self.said(State(stopped: reason), .settings)
        let isOver = [.locked, .cancelled, .left, .alreadySyncing].contains(reason)
        #expect(settings == (isOver ? [] : ["stop.\(reason.rawValue).title"]))
    }

    @Test("What is lost for good is at the top of the list, and is only lost if the key is replaced") func fates() {
        func item(_ id: String, isGone: Bool = false, isHere: Bool = false, canCopy: Bool = false) -> LeftItem {
            LeftItem(key: ItemKey(kind: "note", id: id), entry: id, reason: .unreadable, field: nil, title: nil, date: nil, noteId: nil, size: nil,
                     isGone: isGone, isHeldHere: isHere, hasEarlier: false, canCopy: canCopy, copiedTo: nil)
        }
        let items = [item("gone", isGone: true, isHere: true), item("here", isHere: true), item("copy", isHere: true, canCopy: true), item("lost")]
        #expect(LeftFate.groups(of: items, .replaceKey).map { "\($0.fate) \($0.items.map(\.key.id))" } == [
            #"lost ["lost"]"#, #"copy ["copy"]"#, #"here ["here"]"#, #"gone ["gone"]"#,
        ])
        #expect(LeftFate.groups(of: items, .upgrade).first?.fate == .oldOnly)
    }

    @Test("Progress is read out in quarters") func quarters() {
        func quarter(_ read: Int, _ of: Int?) -> Int? { MoveProgress(read: read, of: of).quarter }
        #expect(quarter(0, 10) == 0 && quarter(24, 100) == 0 && quarter(25, 100) == 25 && quarter(99, 100) == 75)
        #expect(quarter(120, 100) == 100 && quarter(3, nil) == nil && quarter(0, 0) == nil)
    }
}
