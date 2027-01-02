/// Every text that somebody in a `Household` typed, and why one may be gone in the end. It has to be
/// somewhere for ever, unless one of these says why not. Each is noted as it happens, and only of a text
/// that was seen to be there right before.
struct HouseholdTexts {
    /// Whoever typed over it had it in front of them, on the device that it had never left, and no
    /// version of it was made: there's one of a state that is sent, but none as an editor closes.
    private enum Unkept: String {
        case anImport = "typed over before it was sent: an import"
        case closed = "typed over before it was sent: a sitting that ended with the app"
        case earlier = "typed over before it was sent: an earlier sitting"
        /// Version 1's server had it, and the account as it moved. But only an answer makes a version there.
        case unanswered = "typed over after version 1's server had taken it, and its answer was lost"
    }

    private struct Typed {
        let by: String
        let isImported: Bool
        /// The server took a state of a note with it, so there has to be a version.
        var isSent = false
        /// Somebody chose another device's deletion over it, in a conflict.
        var isGivenUp = false
        /// Its save got to the end.
        var isSaved = false
        /// By the same person, on the same device, in the same sitting: never saved, or until a save of
        /// what is there instead had got to the end.
        var isTypedOver = false
        /// The app was closed, or the device lost, with it on the screen and not saved.
        var isUnsaved = false
        /// An import that was skipped, so it was never here.
        var isSkipped = false
        var unkept: Unkept?
        /// Notes that had it in their history. Only their deletion may take it out again.
        var inHistoryOf: Set<String> = []
        /// Somebody who had it on their device deleted its note for good.
        var isDeleted = false
        /// Its note was deleted for good by somebody who hadn't got this version, which was elsewhere then.
        var wentUnseen = false
        /// It was only on a device that was lost.
        var isLeft = false
        /// Its version was only on a device that was lost. Version 1 sends those after the note, and never one that it
        /// made as an upload got no answer. So the account can have a state that is built on this one, and not its text.
        var isVersionLeft = false
        /// The app was closed in the middle of the sitting.
        var isCutOff = false
        /// Version 1's server had it. That makes no version before its answer is there.
        var isTaken = false
        /// It was stored somewhere, and then was nowhere, all before the account moved.
        var wasHere = false
        var wentUnderVersionOne = false
    }

    /// What is typed in a sitting.
    struct Sitting {
        /// Typed in it, and not typed over.
        var fresh: [Int] = []
        /// Typed over on the screen, and still in the stored note until this is saved.
        fileprivate(set) var typedOver: [(text: Int, isFresh: Bool)] = []

        init(fresh: [Int] = []) { self.fresh = fresh }
    }

    private var typed: [Typed] = []

    // MARK: - A text by its mark

    /// A text that is like no other, by its number.
    mutating func new(by member: String, isImported: Bool = false) -> Int {
        typed.append(Typed(by: member, isImported: isImported))
        return typed.count - 1
    }

    static func mark(_ text: Int) -> String { "<\(text)>" }

    /// The texts that are in this one.
    static func marks(_ text: String) -> [Int] {
        text.split(separator: "<").compactMap { part in part.firstIndex(of: ">").flatMap { Int(part[..<$0]) } }
    }

    // MARK: - In the editor

    /// `text` is typed, over `before` if that isn't nil: all that is on the screen.
    mutating func types(_ text: Int, over before: [Int]?, in sitting: inout Sitting) {
        if let before {
            for old in before {
                let isFresh = sitting.fresh.contains(old)
                if isFresh, !typed[old].isSaved { typed[old].isTypedOver = true } else { sitting.typedOver.append((old, isFresh)) }
            }
            sitting.fresh = []
        }
        sitting.fresh.append(text)
    }

    /// The save of `shown` got to the end, in place of `before`. So what was typed over is gone.
    mutating func saves(_ shown: [Int], over before: [Int], by member: String, in sitting: inout Sitting) {
        for (old, isFresh) in sitting.typedOver where before.contains(old) {
            // What was sent has a version, and so has another device's
            guard typed[old].inHistoryOf.isEmpty, typed[old].by == member else { continue }
            if typed[old].isSent {
                if typed[old].isTaken { typed[old].unkept = .unanswered }
            } else if isFresh {
                typed[old].isTypedOver = true
            } else if typed[old].unkept == nil {
                typed[old].unkept = typed[old].isImported ? .anImport : typed[old].isCutOff ? .closed : .earlier
            }
        }
        sitting.typedOver = []
        for text in shown { typed[text].isSaved = true }
    }

    /// The app goes in the middle of it, with `shown` on the screen.
    mutating func cutOff(_ sitting: Sitting, shown: [Int]) {
        for (text, isFresh) in sitting.typedOver where isFresh { typed[text].isCutOff = true }
        for text in sitting.fresh {
            typed[text].isCutOff = true
            if !typed[text].isSaved, shown.contains(text) { typed[text].isUnsaved = true }
        }
    }

    // MARK: - Elsewhere

    mutating func skips(_ text: Int) { typed[text].isSkipped = true }
    mutating func givesUp(_ texts: [Int]) { for text in texts { typed[text].isGivenUp = true } }
    mutating func isSent(_ texts: [Int]) { for text in texts { typed[text].isSent = true } }
    mutating func isInHistory(_ texts: [Int], of noteId: String) { for text in texts { typed[text].inHistoryOf.insert(noteId) } }

    mutating func isTaken(_ texts: [Int]) { for text in texts { typed[text].isTaken = true } }

    /// What version 1 loses isn't what this is about.
    mutating func goesUnderVersionOne(there: Set<Int>) {
        for text in typed.indices {
            if there.contains(text) { typed[text].wasHere = true } else if typed[text].wasHere { typed[text].wentUnderVersionOne = true }
        }
    }

    /// With their note, for good, by somebody who had them.
    mutating func deletes(_ texts: [Int]) { for text in texts { typed[text].isDeleted = true } }
    /// The same, by somebody who didn't.
    mutating func deletesUnseen(_ texts: [Int]) { for text in texts { typed[text].wentUnseen = true } }

    /// A device is lost that had these texts, and these in a history. The others still have `elsewhere`,
    /// and `inHistory` in one.
    mutating func loses(_ texts: [Int], inHistory old: [Int], elsewhere: Set<Int>, inHistory: Set<Int>, neverSent: (Int) -> Bool) {
        for text in texts where !elsewhere.contains(text) { typed[text].isLeft = true }
        // The history may have been nowhere else, and the backup have the text all the same
        for text in old where !inHistory.contains(text) {
            (typed[text].inHistoryOf, typed[text].isSent, typed[text].isVersionLeft) = ([], false, neverSent(text))
        }
    }

    /// Those that no server has had, and that nobody gave up.
    func unsent(of texts: [Int]) -> [String] {
        texts.filter { !typed[$0].isSent && !typed[$0].isTaken && !typed[$0].isGivenUp }.map(Self.mark)
    }

    // MARK: - In the end

    /// Those that aren't `there`, and should be somewhere. The others that aren't are counted by name.
    func lost(there: Set<Int>, isDeletedForGood: (_ noteId: String) -> Bool) -> [String] {
        typed.enumerated().compactMap { index, text in
            if text.isDeleted || text.isLeft || text.isSkipped || there.contains(index) { return nil }
            if !text.inHistoryOf.isEmpty {
                if text.wentUnderVersionOne {
                    Household.count("allowed: an old version that was gone before the account moved")
                    return nil
                }
                // A note's history goes with it, whether or not all of it had come to the device that deleted it
                guard text.wentUnseen, text.inHistoryOf.allSatisfy(isDeletedForGood) else {
                    return "\(Self.mark(index)), which was in a history"
                }
                Household.count("allowed: an old version that went with a note, unseen by who deleted it")
                return nil
            }
            if text.isTypedOver { return nil }
            if text.isUnsaved {
                Household.count("allowed: on the screen and not saved as the app was closed")
                return nil
            }
            guard let unkept = text.unkept else {
                if text.isVersionLeft {
                    Household.count("allowed: an old version from version 1 that was only on a device that was lost")
                    return nil
                }
                guard text.wentUnderVersionOne else { return Self.mark(index) }
                Household.count("allowed: gone before the account moved")
                return nil
            }
            Household.count("allowed: \(unkept.rawValue)")
            return nil
        }
    }
}
