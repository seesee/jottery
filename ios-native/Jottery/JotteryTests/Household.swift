import CryptoKit
import Foundation
import GRDB
import os
import Testing

@testable import Jottery

/// Several devices of one sealed account, on which people do at random what the app offers. The
/// server is honest, but the line can drop, and the app can be closed at any point of a sync.
///
/// One thing happens after another, in a sync's hooks too, so nothing here needs a lock. That holds because whoever waits
/// for a sync lends the turn to its hooks (`lending`), and takes it back only once the server has made every answer: a
/// request that is given up returns at once, while its hook may still be typing. Two at once fail the life.
final class Household: @unchecked Sendable {
    struct Trouble: Error, CustomStringConvertible {
        let description: String
        init(_ description: String) { self.description = description }
    }

    struct Editor {
        var loaded: NoteEditorFields
        var fields: NoteEditorFields
        var sitting = HouseholdTexts.Sitting()
        var id: String { loaded.noteId }
    }

    /// `@unchecked`: as for the household.
    final class Member: @unchecked Sendable {
        let name: String
        var device: SealedDevice
        var editor: Editor?
        var backup: URL?
        /// The notes of the backup that lack what the server had taken by then.
        var backupBehind: [String: ChainBehind] = [:]
        /// The files it had as it joined.
        var strays: Set<String> = []

        init(_ name: String, _ device: SealedDevice) { (self.name, self.device) = (name, device) }
    }

    /// Something deleted for good, and what whoever did it had seen of it. `date`: if that device hadn't joined
    /// yet, as then the later of the two wins. `other`: the token of the other side, if the note waited in a
    /// conflict. The deletion isn't built on that, so it can come back.
    private struct Purge {
        let name, by: String
        let seen: Set<String>
        let date: Date?
        let other: String?
        /// The tokens under which other devices held it as unsent then, if only because they never heard that their
        /// upload got through. That outlives a deletion (rows 13 and 17 of docs/sync-rules-fixture.json).
        let unsentElsewhere: Set<String>
        /// The same of those that were put in the bin and nothing else. If one gets there before the deletion, that isn't
        /// built on it, and the note is in the bin again (row 7).
        let binnedElsewhere: Set<String>
        /// The texts of other devices on which it waited in a conflict. Such a side is unsent, and as it joins it gets a token
        /// that may have nothing of those above in its chain.
        let waitingElsewhere: [[Int]]
        /// That of the deletion itself, newest first. Nil if it has no token, as it was made before joining.
        let chain: [String]?
    }

    enum Line { case good, bad, closes, busy }

    /// What becomes of the account: it's sealed and stays so, or it began with version 1 and is moved, by another device or
    /// by one of these, or it's sealed and one of these gives it another key.
    enum Life: CaseIterable, Sendable { case sealed, moved, upgraded, replaced }

    static let key = SealedDevice.key
    /// How often each thing was done, over all runs.
    static let done = OSAllocatedUnfairLock(initialState: [String: Int]())
    static func count(_ what: String, _ more: Int = 1) { done.withLock { $0[what, default: 0] += more } }

    private(set) var members: [Member] = []
    private(set) var log: [String] = []
    private var texts = HouseholdTexts()
    /// Notes that somebody deleted for good. One that others had changed meanwhile can be back.
    private(set) var deleted: Set<String> = []
    /// Notes that were deleted for good, and that somebody took out of the bin where they were held. They come back as
    /// they were there, and the rest of their history has gone with the deletion.
    private var takenBack: Set<String> = []
    /// Files that were only on a device that was lost: a note can go up before its file has.
    private(set) var lostFiles: Set<String> = []
    /// Files that somebody deleted with their note, or removed from it, before they had gone up. If the note or a
    /// version that names one had, and another device brings the note back or has it too, nobody has the file.
    private(set) var deletedFiles: Set<String> = []
    /// Files that somebody removed from their note as it was being sent, by the versions that name them:
    /// it was sealed already, and that state's version not made yet. They were nowhere else.
    private(set) var removedFiles: [String: Set<String>] = [:]
    /// Those of the sync that runs that may turn out to be such, with their notes.
    private var removing: [(file: String, noteId: String)] = []
    /// By device that was lost, the notes that its backup has brought back so.
    private var behind: [String: [String: ChainBehind]] = [:]
    private var random: SealedSyncRandomTests.Seeded
    /// Apart from the other, so that it changes nothing else in a life.
    private var lateness: SealedSyncRandomTests.Seeded
    /// Requests that were given up, and that the server hasn't got to yet, with whose they are.
    private var late: [(FakeSealedServer.Request, Member)] = []
    private var number = 0
    private var opened: [String: [Int]] = [:]
    private var openedTags: [String: String] = [:]

    private let life: Life
    /// Whether they began with version 1. Each device then joins when it gets to it, once the account has moved.
    var isFromBefore: Bool { life == .moved || life == .upgraded }
    /// Whether one of these moves the account.
    private var movesItself: Bool { life == .upgraded || life == .replaced }
    private var hasMoved: Bool
    /// Those of the account as it is now.
    private var keys = ChangeVault.syncKeys
    private var items: SealedItems { SealedItems(key: key, keys: keys) }
    private var account: TestAccount { members[0].device.account }
    /// Of every vault, and of the account. A move takes one that is quick.
    private var password: String { movesItself ? MadeUp.Quick.password : SealedDevice.password }
    /// The move that runs, for the person to stop, and who runs it.
    private var moving: Task<MoveOutcome, Never>?
    private var mover: Member?
    private var stopsAt = Int.max
    private var isToStop = false
    /// What each device has had of each note and saved search, by name: all that is in one, and its date.
    private var states: [String: [String: Set<String>]] = [:]
    /// What somebody deleted for good, with what they had seen of it.
    private var purges: [Purge] = []
    /// What each device has in the history of each note that it has.
    private var histories: [String: [String: Set<Int>]] = [:]

    /// A note of version 1 that no sealed account can have, for its id. Each device that moves the account keeps it as a
    /// copy. Somebody works on in the note elsewhere, and one of its files takes its time. The people here leave it alone.
    private struct Odd {
        let number: Int
        /// How often it was changed. The text says which state it is.
        var state = 0
        var hasFile = false
        var id: String { "odd-\(number)" }
        var file: String { "odd-file-\(number)" }
        var text: String { "\(id) as of \(state)" }

        static func isOne(_ id: String) -> Bool { id.hasPrefix("odd-") }
        /// Those that a text has.
        static func states(in text: String) -> [String] { text.matches(of: /odd-\d+ as of \d+/).map { String($0.0) } }
    }
    private var odds: [Odd] = []
    /// What a copy has, with its history. `isOwn`: its text is somebody's here, and no longer that of the note.
    private struct InCopy {
        var typed: Set<Int> = []
        var states: Set<String> = []
        var isOwn = false
        var chain: [String] = []
        var isUnsent = false

        /// Somebody went on with it on another device, and a sync brought that, as it does for any note. What the move writes is unsent.
        func isFollowed(by next: InCopy) -> Bool { !isUnsent && !next.isUnsent && next.chain.dropFirst().contains { $0 == chain.first } }
    }
    /// The copies of them that were ever seen, and what each device had in those, with their history.
    private var copies: Set<String> = []
    private var inCopies: [String: [String: InCopy]] = [:]
    /// How many things the move that runs has copied so far.
    private var copied = 0
    /// States that somebody typed over in a copy, or deleted with it.
    private var givenUpStates: Set<String> = []

    // What the hooks of the sync that runs go by
    private var line = Line.good
    private var steps = 0
    private var closesAt = 0
    private var actsAt = 0
    private var isActing = false

    /// Whether somebody is at something: the life itself, or a hook while that waits.
    private struct Turn {
        enum Holder { case life, hook(String) }

        /// Nil while the life waits and no hook acts.
        var holder: Holder? = .life
        /// The person has stopped the move that runs. A server isn't done with a request by then that nobody waits for.
        var hasStopped = false
        var overlaps: [String] = []
    }
    private var turn = Turn()
    /// Guards `turn`, and says when it's given away.
    private let turns = NSCondition()
    /// What was about to happen while something else did. It makes a life worthless, whatever its end looks like.
    var overlaps: [String] { turns.withLock { turn.overlaps } }

    var server: FakeSealedServer { members[0].device.server }
    private var key: SymmetricKey { Self.key }

    init(seed: UInt64, count: Int, life: Life = .sealed) throws {
        (random, lateness) = (.init(state: seed), .init(state: seed &* 0x9E37_79B9_7F4A_7C15))
        (self.life, hasMoved) = (life, life == .sealed)
        let isFromBefore = life == .moved || life == .upgraded
        let first = try isFromBefore ? SealedDevice.before() : SealedDevice()
        members = try zip(["A", "B", "C"], 0..<count).map { name, index in
            Member(name, index == 0 ? first : try isFromBefore ? first.anotherBefore() : first.another())
        }
        if movesItself {
            for member in members { try member.device.isLocked(with: password) }
            if life == .replaced { try first.accountOpens(with: password) }
        }
        guard isFromBefore else { return }
        // The dates of version 1 decide what becomes of its deletions, and the app makes them
        for member in members { member.device.clock.set(Date()) }
        var old = OldAccount()
        if movesItself { old.write(try first.oldKey(with: password)) }
        if life == .upgraded, chance(0.5) {
            odds = (1...1 + below(2)).map { Odd(number: $0) }
            for index in odds.indices { try change(index, in: &old, hasFile: chance(0.4)) }
        }
        server.vault(of: first.account) { [old] in ($0.state, $0.generation, $0.keyId, $0.old) = ("legacy", 0, "", old) }
    }

    /// What was done, once nobody does anything any more.
    func story() async -> String {
        await server.hasAnswered()
        return log.joined(separator: "\n")
    }

    /// Let go of the databases, and delete them.
    func close() {
        server.change { ($0.before, $0.after) = ({ _ in nil }, { _, _ in nil }) }
        for member in members {
            member.device.around.state.withLock { $0 = SealedDevice.Around.State() }
            if let backup = member.backup { try? FileManager.default.removeItem(at: backup) }
            Self.discard(member.device)
        }
    }

    private static func discard(_ device: SealedDevice) {
        let path = device.db.dbPool.path
        try? device.db.dbPool.close()
        try? FileManager.default.removeItem(at: URL(fileURLWithPath: path).deletingLastPathComponent())
    }

    // MARK: - Chance

    private func chance(_ of: Double) -> Bool { Double.random(in: 0..<1, using: &random) < of }
    private func below(_ count: Int) -> Int { Int.random(in: 0..<count, using: &random) }
    private func pick<Element>(_ all: [Element]) -> Element { all[below(all.count)] }
    private func some<Element>(_ all: [Element]) -> [Element] { all.filter { _ in chance(0.4) } }
    private func tag() -> String { pick(["Work", "work", "home", "t:Titled", "tag \(below(4))"]) }

    private func say(_ what: String, _ member: Member? = nil) { log.append("\(member?.name ?? "-") \(what)") }
    private func short(_ id: String) -> String { String(id.prefix(4)) }

    private func mark(_ text: Int) -> String { HouseholdTexts.mark(text) }
    private func marks(_ text: String) -> [Int] { HouseholdTexts.marks(text) }

    private func file(_ member: Member, _ ending: String = "txt") throws -> AttachmentRef {
        number += 1
        return try AppState.storeEncryptedAttachment(
            Data("file \(number)".utf8), filename: "\(number).\(ending)", mimeType: "text/plain", key: key, in: member.device.files
        )
    }

    // MARK: - What people do

    enum Act: String, CaseIterable {
        case write, draw, type, addFile, removeFile, retag, wrap, leave, redraw, addPage, removePage, pin, archive, unarchive
        case lock, unlock, bin, restore, purge, duplicate, goBack, combine, tagMany, colourMany, archiveMany, binMany
        case importNote, search, settle, tidy, backUp, putBackupBack

        var often: Int {
            switch self {
            case .type: 9
            case .settle: 5
            case .write, .leave: 3
            case .draw, .bin, .redraw, .addFile, .restore, .purge: 2
            default: 1
            }
        }

        static let bag = allCases.flatMap { Array(repeating: $0, count: $0.often) }
    }

    private func notes(_ member: Member, _ which: (NoteRecord) -> Bool = { _ in true }) throws -> [NoteRecord] {
        try member.device.read { try NoteRecord.order(Column.rowID).fetchAll($0) }.filter { !Odd.isOne($0.id) && which($0) }
    }

    private func one(_ member: Member, _ which: (NoteRecord) -> Bool) throws -> String? {
        let all = try notes(member, which)
        return all.isEmpty ? nil : pick(all).id
    }

    private static func isEditable(_ note: NoteRecord) -> Bool { !note.deleted && !note.locked && !note.archived }
    private static func isDrawing(_ note: NoteRecord) -> Bool { note.syntaxLanguage == NoteType.drawing }

    /// All that needs no waiting for, so that it can happen at any step of a sync too. An editor whose
    /// text can't be saved in its note any more stays open until `follow`.
    private func act(_ act: Act, _ member: Member) throws {
        let (device, repo) = (member.device, member.device.notes)
        func to(_ what: String, _ which: (NoteRecord) -> Bool, closes: Bool = true, _ change: (String) throws -> Void) throws {
            guard let id = try one(member, which) else { return }
            // As the list does: what is typed there is saved first
            if closes, member.editor?.id == id, try !leave(member) { return }
            say("\(what) \(short(id))", member)
            try change(id)
        }
        func toMany(_ what: String, _ which: (NoteRecord) -> Bool = { !$0.deleted }, _ change: ([String]) throws -> Void) throws {
            guard try leave(member) else { return }
            let chosen = some(try notes(member, which).map(\.id))
            guard !chosen.isEmpty else { return }
            say("\(what) \(chosen.map(short))", member)
            try change(chosen)
        }

        switch act {
        case .write:
            let text = texts.new(by: member.name)
            let files = chance(0.3) ? [try file(member)] : []
            let note = try repo.create(content: mark(text), tags: chance(0.5) ? [tag()] : [], attachments: files, key: key)
            say("writes \(short(note.id)) \(mark(text))", member)
        case .draw:
            let text = texts.new(by: member.name)
            let pages = [try file(member, "ink.png"), try file(member, "ink.png")]
            let content = pages.reduce(mark(text)) { DrawingNoteText.appending($0, label: "Page", attachmentId: $1.id) }
            let note = try repo.create(content: content, attachments: pages, syntaxLanguage: NoteType.drawing, key: key)
            say("draws \(short(note.id)) \(mark(text))", member)
        case .type:
            if member.editor == nil { try openEditor(member) }
            try type(member, saves: chance(0.12) ? 20 + below(45) : 1 + below(3))
        case .addFile:
            try to("adds a file to", { Self.isEditable($0) && !Self.isDrawing($0) }, closes: false) {
                try repo.addAttachment(noteId: $0, ref: file(member), key: key)
            }
        case .removeFile:
            try to("removes a file from", { Self.isEditable($0) && !Self.isDrawing($0) && $0.attachments != "[]" }, closes: false) { id in
                let file = pick(SyncService.decodeAttachments(try #require(try device.stored(id)).attachments))
                try remove(file.id, of: id, member) { try repo.removeAttachment(noteId: id, attachmentId: file.id, key: key) }
            }
        case .retag, .wrap:
            if member.editor == nil { try openEditor(member) }
            guard var editor = member.editor else { return }
            let tag = tag()
            if act == .wrap {
                editor.fields.wordWrap.toggle()
                editor.fields.showPreview.toggle()
            } else if editor.fields.tags.contains(tag) {
                editor.fields.tags.removeAll { $0 == tag }
            } else {
                editor.fields.tags.append(tag)
            }
            member.editor = editor
            say("\(act) \(short(editor.id))", member)
            try save(member)
        case .leave: _ = try leave(member)
        case .redraw:
            try to("redraws a page of", { Self.isEditable($0) && Self.isDrawing($0) && $0.attachments != "[]" }) { id in
                let page = pick(SyncService.decodeAttachments(try #require(try device.stored(id)).attachments))
                number += 1
                _ = try repo.replaceAttachment(
                    noteId: id, attachmentId: page.id, data: Data("file \(number)".utf8), filename: "\(number).ink.png",
                    mimeType: "image/png", key: key
                )
            }
        case .addPage:
            try to("adds a page to", { Self.isEditable($0) && Self.isDrawing($0) }) { id in
                number += 1
                let page = try AttachmentRepository.seal(
                    Data("file \(number)".utf8), filename: "\(number).ink.png", mimeType: "image/png", key: key
                )
                try repo.editTextAndAttachments(noteId: id, storing: page, key: key) { content, files in
                    (DrawingNoteText.appending(content, label: "More", attachmentId: page.ref.id), files + [page.ref])
                }
            }
        case .removePage:
            try to("removes a page of", { Self.isEditable($0) && Self.isDrawing($0) && $0.attachments != "[]" }) { id in
                let page = pick(SyncService.decodeAttachments(try #require(try device.stored(id)).attachments))
                try remove(page.id, of: id, member) {
                    try repo.editTextAndAttachments(noteId: id, key: key) { content, files in
                        (DrawingNoteText.removing(content, attachmentId: page.id), files.filter { $0.id != page.id })
                    }
                }
            }
        case .pin: try to("pins", { !$0.deleted }, closes: false) { try repo.togglePin(id: $0, key: key) }
        case .archive: try to("archives", { !$0.deleted && !$0.archived }) { try repo.archive(id: $0, key: key) }
        case .unarchive: try to("unarchives", { !$0.deleted && $0.archived }) { try repo.unarchive(id: $0, key: key) }
        case .lock: try to("locks", { !$0.deleted && !$0.locked }) { try repo.toggleLock(id: $0, key: key) }
        case .unlock: try to("unlocks", { !$0.deleted && $0.locked }) { try repo.toggleLock(id: $0, key: key) }
        case .bin: try to("bins", { !$0.deleted && !$0.locked }) { try repo.softDelete(id: $0, key: key) }
        case .restore: try to("restores", { $0.deleted }) { try repo.restore(id: $0, key: key) }
        case .purge:
            // Often one that waits in a conflict, as its other side has files that nothing else may name
            if chance(0.5), let id = try conflicts(member).first, try leave(member), let note = try device.stored(id), !note.locked {
                if !note.deleted { try repo.softDelete(id: id, key: key) }
                say("deletes \(short(id)) for good, conflict and all", member)
                Self.count("deleted for good in a conflict")
                try purge([id], member) { try repo.permanentlyDelete(id: id, key: key) }
                return
            }
            try to("deletes for good", { $0.deleted }) { id in
                try purge([id], member) { try repo.permanentlyDelete(id: id, key: key) }
            }
        case .duplicate:
            try to("duplicates", { !$0.deleted }) { id in
                let note = try #require(try repo.get(id: id, key: key))
                let (files, newIds) = try copies(of: try #require(try device.stored(id)), member)
                _ = try repo.create(
                    content: NoteCombining.content(note.content, followingCopies: newIds), tags: note.tags, copying: note,
                    attachments: files, key: key
                )
            }
        case .goBack:
            try to("goes back to a version of", Self.isEditable) { id in
                let versions = try device.history(id)
                guard !versions.isEmpty else { return }
                let version = pick(versions)
                let lacking = try SyncService.decodeAttachments(version.attachments).map(\.data).filter { try !device.files.hasBlob(id: $0) }
                do {
                    try repo.restoreVersion(version, noteId: id, fetchedBlobs: [:], unavailableBlobs: Set(lacking), key: key)
                } catch AppStateError.versionAttachmentUnavailable {
                    say("can't, as a file of it isn't here", member)
                }
            }
        case .combine:
            try toMany("combines", Self.isEditable) { ids in
                let chosen = NoteCombining.combinable(try ids.compactMap { try repo.get(id: $0, key: key) })
                guard chosen.count > 1 else { return }
                do {
                    _ = try repo.combine(chosen, mergeTags: chance(0.5), key: key)
                } catch NoteCombining.Failure.attachmentNotOnDevice {
                    say("can't, as a file isn't here", member)
                }
            }
        case .tagMany:
            let (tag, isAdding) = (tag(), chance(0.7))
            try toMany("tags") { ids in
                for id in ids {
                    guard let note = try repo.get(id: id, key: key) else { continue }
                    try repo.update(note, key: key) { note in
                        let has = note.tags.contains(tag)
                        if isAdding { note.tags.append(contentsOf: has ? [] : [tag]) } else { note.tags.removeAll { $0 == tag } }
                        return has != isAdding
                    }
                }
            }
        case .colourMany:
            let colour = pick(["red", "blue", nil])
            try toMany("colours") { ids in
                for id in ids {
                    guard let note = try repo.get(id: id, key: key) else { continue }
                    try repo.update(note, key: key) { $0.color = colour; return true }
                }
            }
        case .archiveMany: try toMany("archives") { try repo.archive(ids: $0, key: key) }
        case .binMany: try toMany("bins") { try repo.softDelete(ids: $0, key: key) }
        case .importNote: try importNote(member)
        case .search: try search(member)
        case .settle: break
        case .tidy:
            guard try leave(member) else { return }
            // What the app does as it starts, a month later for the bin
            let days = pick([1.0, 31])
            member.device.clock.pass(days: days)
            guard days > 30 else { return }
            let bin = try notes(member) { $0.deleted }.map(\.id)
            say("empties the bin of \(bin.map(short))", member)
            try purge(bin, member) { try repo.purgeOldDeletedNotes(olderThan: -1, key: key) }
        case .backUp:
            guard try leave(member) else { return }
            say("backs up", member)
            try backUp(member)
        case .putBackupBack:
            guard let backup = member.backup, try leave(member) else { return }
            say("puts its backup back", member)
            try restore(backup, to: member.device)
            try putsBack(all: member)
        }
    }

    /// Something at random, at a time when nothing keeps it from waiting.
    private func act(_ member: Member, _ chosen: Act? = nil) async throws {
        let chosen = chosen ?? pick(Act.bag)
        Self.count("\(chosen)")
        if chosen == .settle {
            if let id = try conflicts(member).first { try await settle(id, member) }
        } else {
            try act(chosen, member)
        }
        try await follow(member)
        try look(member)
    }

    /// As `AppState.copyFiles` has them.
    private func copies(of note: NoteRecord, _ member: Member) throws -> (files: [AttachmentRef], newIds: [String: String]) {
        var newIds: [String: String] = [:]
        let files = try SyncService.decodeAttachments(note.attachments).map { ref in
            guard let blob = try member.device.files.getBlob(id: ref.data) else { return ref }
            let newId = UUID().uuidString.lowercased()
            newIds[ref.id] = newId
            try member.device.files.storeBlob(id: newId, mimeType: ref.mimeType, size: ref.size, data: blob)
            return ref.copied(to: newId)
        }
        return (files, newIds)
    }

    private func importNote(_ member: Member) throws {
        guard try leave(member) else { return }
        let strategy = pick(ImportService.Strategy.allCases + [.replace, .replace])
        // Best over what nobody else has
        let unsent = chance(0.6) ? try one(member) { !$0.locked && $0.needsSync } : nil
        let over = try unsent ?? (chance(0.7) ? one(member) { !$0.locked } : nil)
        let text = texts.new(by: member.name, isImported: true)
        number += 1
        let file = ExportService.ExportAttachment(filename: "\(number).txt", mimeType: "text/plain", data: Data("file \(number)".utf8).base64EncodedString())
        // Before and after everything else
        let at = pick(["2026-01-05T10:00:00.000Z", "2099-01-05T10:00:00.000Z"])
        let note = ExportService.ExportNote(
            id: over ?? UUID().uuidString.lowercased(), createdAt: at, modifiedAt: at, content: mark(text), tags: [tag()],
            attachments: chance(0.5) ? [file] : [], pinned: false, archived: false, locked: false, wordWrap: nil, syntaxLanguage: nil,
            showPreview: nil, color: nil
        )
        say("imports \(mark(text)) over \(over.map(short) ?? "nothing"), \(strategy)", member)
        let result = try ImportService.importNotes(
            ExportService.ExportData(version: "1.0", exportDate: at, notes: [note]), strategy: strategy,
            noteRepo: member.device.notes, attachmentRepo: member.device.files, key: key
        )
        guard result.errors.isEmpty else { throw Trouble("the import failed: \(result.errors)") }
        if result.imported == 0 { texts.skips(text) } else if let over { putsBack(["note \(over)"]) }
    }

    private func search(_ member: Member) throws {
        let repo = member.device.searches
        let all = try repo.listAll(key: key)
        number += 1
        switch pick(["make", "make", "change", "delete", "sort"]) {
        case "change" where !all.isEmpty: try repo.update(id: pick(all).id, name: "search \(number)", query: "#work", key: key)
        case "delete" where !all.isEmpty:
            let id = pick(all).id
            try see(member)
            try purged("search \(id)", member)
            try repo.delete(id: id, key: key)
        case "sort" where !all.isEmpty: _ = try repo.reorder(all.shuffled(using: &random), key: key)
        default: _ = try repo.create(name: "search \(number)", query: "#work", key: key)
        }
        say("changes the searches", member)
    }

    /// Delete notes for good, with every text that this device has of them.
    private func purge(_ ids: [String], _ member: Member, _ change: () throws -> Void) throws {
        let seen = try textsHere(member).filter { ids.contains($0.noteId) }
        var elsewhere = try members.filter { $0 !== member }.flatMap(textsHere).filter(\.isVersion).map { ($0.noteId, $0.texts) }
        for case .version(let version) in try onServer().values { elsewhere.append((version.noteId, marks(version.content))) }
        let had = try storedFiles(member)
        try see(member)
        let others = try Dictionary(uniqueKeysWithValues: conflicts(member).map { ($0, try member.device.conflict($0)?.serverContentHash) })
        try change()
        deletedFiles.formUnion(try had.subtracting(members.flatMap(storedFiles)).subtracting(serverFiles()))
        let left = Set(try notes(member).map(\.id))
        for (id, _, texts) in seen where !left.contains(id) { self.texts.deletes(texts) }
        let gone = Set(ids).subtracting(left)
        for (id, texts) in elsewhere where gone.contains(id) { self.texts.deletesUnseen(texts) }
        deleted.formUnion(gone)
        for id in gone {
            // It may be back from another device before anybody looks here
            histories[member.name]?[id] = nil
            try purged("note \(id)", member, other: others[id] ?? nil)
        }
    }

    // MARK: - Backups

    private func backUp(_ member: Member) throws {
        let url = FileManager.default.temporaryDirectory.appendingPathComponent("jottery-household-\(UUID().uuidString)")
        let device = member.device
        // Names no key, so the vault's own is used
        let vault = EncryptionRepository(db: device.db)
        if try vault.get() == nil {
            try vault.store(EncryptionMetadata(salt: "", iterations: 0, createdAt: "2026-01-01T00:00:00.000Z", algorithm: "AES-256-GCM"))
        }
        try Self.inNoTask { [key] in
            try BackupService.writeBackup(
                to: url, noteRepo: device.notes, attachmentRepo: device.files, savedSearchRepo: device.searches, encryptionRepo: vault, key: key
            )
        }
        if let old = member.backup { try? FileManager.default.removeItem(at: old) }
        member.backup = url
        member.backupBehind = try chainsBehind(member)
    }

    /// What a person does meanwhile isn't part of a move. Done by a hook in the move's own task, a backup would end as that is stopped.
    private static func inNoTask<Value: Sendable>(_ work: @escaping @Sendable () throws -> Value) throws -> Value {
        let (isDone, result) = (DispatchSemaphore(value: 0), OSAllocatedUnfairLock<Result<Value, any Error>?>(initialState: nil))
        Thread.detachNewThread {
            let made = Result { try work() }
            result.withLock { $0 = made }
            isDone.signal()
        }
        isDone.wait()
        return try result.withLock { $0! }.get()
    }

    private func restore(_ url: URL, to device: SealedDevice) throws {
        let result = try Self.inNoTask { [password, key] in
            try BackupService.restoreBackup(
                from: url, password: password, noteRepo: device.notes, versionRepo: device.versions, attachmentRepo: device.files,
                savedSearchRepo: device.searches, currentKey: key
            )
        }
        guard result.skipped == 0 else { throw Trouble("the backup lacks \(result.skipped)") }
    }

    /// The device is lost, and an old backup goes into a new vault, which joins before or after.
    private func loseDevice(_ member: Member) throws {
        guard let backup = member.backup else { return }
        Self.count("a device lost")
        // From before, its vault is an ordinary one that joins in its own time
        let isJoinedFirst = chance(0.5) && !isFromBefore
        say("starts again with its backup, joined \(isJoinedFirst ? "before" : "after")", member)
        let (here, had) = (try textsHere(member), try storedFiles(member))
        cutOff(member)
        let old = member.device
        let hadJoined = try old.sync.isJoined()
        // Those aren't in a backup, and nobody else ever had them
        let onlyThere = try Set(old.read { try NoteVersionRecord.fetchAll($0) }.filter(\.isDeviceLocal).flatMap { try marks(sealed: $0.content) })
        member.editor = nil
        member.device = try SealedDevice(on: old.server, as: old.account, joined: isJoinedFirst)
        if isFromBefore || movesItself { try member.device.isLocked(with: password) }
        if isFromBefore { member.device.clock.set(old.clock.now) }
        histories[member.name] = nil
        // Nobody heard of what it deleted and hadn't sent
        let marked = try old.read { try SavedSearchRepository.SavedSearchRecord.fetchAll($0) }.filter { $0.deleted && $0.needsSync }
        let unheard = Set(try old.sync.deletions().filter { !$0.sent }.map { "\($0.kind) \($0.id)" } + marked.map { "search \($0.id)" })
        purges.removeAll { $0.by == member.name && unheard.contains($0.name) }
        Self.discard(old)
        try restore(backup, to: member.device)
        if !isJoinedFirst, !isFromBefore { try member.device.join() }
        // A new vault that never synced has nothing to say against a deletion, unless it's in the account already,
        // but for what was unsent as the backup was made, or that no server had then
        if isJoinedFirst || !isFromBefore {
            try putsBack(all: member)
        } else {
            putsBack(try notes(member, { $0.isMarkedUnsent && !$0.isOnlyLacked }).map { "note \($0.id)" })
        }
        behind[member.name] = member.backupBehind
        lostFiles.formUnion(try had.subtracting(members.flatMap(storedFiles)).subtracting(serverFiles()))
        var inHistory = Set(try members.flatMap(textsHere).filter(\.isVersion).flatMap(\.texts))
        for case .version(let version) in try onServer().values { inHistory.formUnion(marks(version.content)) }
        texts.loses(
            here.flatMap(\.texts), inHistory: here.filter(\.isVersion).flatMap(\.texts), elsewhere: try everyText(), inHistory: inHistory,
            neverSent: { !hadJoined || onlyThere.contains($0) }
        )
    }

    // MARK: - The editor

    private func openEditor(_ member: Member) throws {
        guard let id = try one(member, { Self.isEditable($0) && !Self.isDrawing($0) }),
              let note = try member.device.notes.get(id: id, key: key) else { return }
        let fields = NoteEditorFields(note: note)
        member.editor = Editor(loaded: fields, fields: fields)
        say("opens \(short(id))", member)
    }

    /// The app goes with an editor open, and with what wasn't saved.
    private func cutOff(_ member: Member) {
        guard let editor = member.editor else { return }
        texts.cutOff(editor.sitting, shown: marks(editor.fields.content))
        member.editor = nil
    }

    private func type(_ member: Member, saves: Int, savesLast: Double = 0.7) throws {
        guard member.editor != nil else { return }
        if saves > Chain.maxLength { Self.count("a sitting longer than a chain") }
        for save in 1...saves {
            try look(member)
            guard var editor = member.editor else { return }
            let (text, isKeeping, before) = (texts.new(by: member.name), chance(0.3), marks(editor.fields.content))
            let mark = mark(text)
            editor.fields.content = isKeeping ? "\(editor.fields.content)\n\(mark)" : mark
            if save == 1 { say("types \(mark)\(saves > 1 ? " and \(saves - 1) more" : "") in \(short(editor.id))", member) }
            texts.types(text, over: isKeeping ? nil : before, in: &editor.sitting)
            member.editor = editor
            // The last may still be unsaved when something else happens
            if save < saves || chance(savesLast) { guard try self.save(member) else { return } }
        }
    }

    /// Returns false if the note can't take it: then it has to go into a new one.
    @discardableResult
    private func save(_ member: Member) throws -> Bool {
        guard var editor = member.editor, editor.fields != editor.loaded else { return true }
        let (repo, stored) = (member.device.notes, try member.device.notes.get(id: editor.id, key: key))
        if !editor.sitting.typedOver.isEmpty { try look(member) }
        do {
            guard let latest = stored else { return false }
            let base = NoteEditorFields(note: editor.loaded.applied(to: latest))
            try repo.update(editor.fields.applied(to: latest), over: .fields(base), isTyped: true, key: key)
        } catch let error as AppStateError where error.meansNewNote {
            return false
        }
        texts.saves(
            marks(editor.fields.content), over: stored.map { marks($0.content) } ?? [], by: member.name, in: &editor.sitting
        )
        guard let stored = try repo.get(id: editor.id, key: key) else { return true }
        editor.loaded = NoteEditorFields(note: stored)
        editor.fields = editor.loaded
        member.editor = editor
        return true
    }

    /// Returns false if the editor has to stay, for its text to go into a new note.
    private func leave(_ member: Member) throws -> Bool {
        guard let editor = member.editor else { return true }
        guard try save(member) else { return false }
        say("leaves \(short(editor.id))", member)
        member.editor = nil
        return true
    }

    /// As the app does it.
    private func saveInNewNote(_ member: Member) async throws {
        guard let editor = member.editor else { return }
        let made = try await Self.newNote(for: editor, on: member.device)
        Self.count(made == nil ? "nothing to save in a new note" : "typed on in a new note")
        say(made.map { "goes on in a new note \(short($0))" } ?? "had nothing to save", member)
        member.editor = nil
        guard let made, let note = try member.device.notes.get(id: made, key: key) else { return }
        let fields = NoteEditorFields(note: note)
        member.editor = Editor(loaded: fields, fields: fields, sitting: .init(fresh: editor.sitting.fresh))
    }

    @MainActor private static func newNote(for editor: Editor, on device: SealedDevice) async throws -> String? {
        let state = try await TypingApp.app(on: device)
        // Or it would start a sync by itself
        state.syncService = nil
        state.selectedNoteId = editor.id
        try state.saveEditInNewNote(editor.fields, over: editor.loaded)
        return state.selectedNoteId.flatMap { $0 == editor.id ? nil : $0 }
    }

    /// The open note may have changed under the editor.
    private func follow(_ member: Member) async throws {
        guard var editor = member.editor else { return }
        let (device, isChanged) = (member.device, editor.fields != editor.loaded)
        guard let raw = try device.stored(editor.id), Self.isEditable(raw), !Self.isDrawing(raw),
              let note = try device.notes.get(id: editor.id, key: key) else {
            if try !save(member) { try await saveInNewNote(member) } else { member.editor = nil }
            return
        }
        let incoming = NoteEditorFields(note: note)
        if !isChanged {
            if incoming != editor.loaded { editor.sitting.fresh = [] }
            (editor.loaded, editor.fields) = (incoming, incoming)
        } else if incoming != editor.loaded {
            if incoming != editor.fields { try device.versions.createVersion(from: raw, reason: "pre-overwrite", key: key) }
            editor.loaded = incoming
        }
        member.editor = editor
    }

    // MARK: - Conflicts

    private func conflicts(_ member: Member) throws -> [String] {
        try member.device.read {
            try String.fetchAll($0, sql: "SELECT note_id FROM note_sync_metadata WHERE conflict_data IS NOT NULL ORDER BY rowid")
        }
    }

    private func settle(_ id: String, _ member: Member) async throws {
        guard let conflict = try member.device.conflict(id) else { throw Trouble("a conflict can't be read") }
        if member.editor?.id == id, try !leave(member) { try await saveInNewNote(member) }
        let isDrawing = conflict.offersBothDrawings
        let strategy = pick([ConflictResolutionStrategy.keepLocal, .keepServer, .keepBoth] + (isDrawing ? [.keepBothDrawings] : []))
        say("settles \(short(id)): \(strategy)", member)
        Self.count("settled: \(strategy)\(conflict.serverDeletedForGoodAt == nil ? "" : ", over a deletion")\(isActing ? ", during a sync" : "")")
        guard try await member.device.service.resolveConflict(noteId: id, strategy: strategy) else {
            throw Trouble("the service doesn't know the conflict over \(short(id))")
        }
        if strategy == .keepServer, conflict.serverDeletedForGoodAt != nil, let note = try member.device.stored(id) {
            texts.givesUp(try marks(sealed: note.content))
        }
    }

    // MARK: - One after another

    /// After a stop the move goes on to its end while the server still answers what it had asked, so their hooks wait for
    /// each other. And a request can still start that was cancelled: once the life goes on, that one's hooks do nothing.
    private func takesTurn(_ holder: Turn.Holder, isRequest: Bool = false) -> Bool {
        turns.withLock {
            while turn.hasStopped, case .hook = holder, case .hook? = turn.holder { turns.wait() }
            guard let other = turn.holder else {
                turn.holder = holder
                return true
            }
            if isRequest, turn.hasStopped { return false }
            turn.overlaps.append("\(holder), during \(other)")
            return false
        }
    }

    private func endsTurn(byStop: Bool = false) {
        turns.withLock {
            turn.holder = nil
            turn.hasStopped = turn.hasStopped || byStop
            turns.broadcast()
        }
    }

    /// Wait for something in which hooks act.
    private func lending<Outcome>(_ what: String, _ run: () async throws -> Outcome) async throws -> Outcome {
        endsTurn()
        let outcome: Result<Outcome, any Error>
        do { outcome = .success(try await run()) } catch { outcome = .failure(error) }
        await server.hasAnswered()
        guard takesTurn(.life) else { throw Trouble("a hook still acts after \(what)") }
        return try outcome.get()
    }

    /// A hook, which does nothing if it isn't its turn. A stop of the move comes after everything else: what waits for
    /// this goes on then.
    private func acting<Outcome>(_ what: String, isRequest: Bool = false, _ act: () -> Outcome) -> Outcome? {
        guard takesTurn(.hook(what), isRequest: isRequest) else { return nil }
        // What somebody does may have another device sync, and isn't the move's doing
        if !isActing { watch { try copiesAreKept(during: what) } }
        let outcome = act()
        watch { if let mover { try lookAtCopies(of: mover) } }
        // The account can have moved before anybody looks again
        if what == "after v1/sync/push" {
            do { try notesWhatIsTaken() } catch { failures.append("\(what): \(error)") }
        }
        let stopping = isToStop ? moving : nil
        isToStop = false
        endsTurn(byStop: stopping != nil)
        stopping?.cancel()
        return outcome
    }

    // MARK: - Syncing

    /// A step of the sync that runs. Returns whether the app is closed there.
    private func pass(_ member: Member) -> Bool {
        guard !isActing else { return false }
        steps += 1
        if steps == stopsAt { isToStop = true }
        switch line {
        case .good, .bad: return false
        case .closes: return steps >= closesAt
        case .busy:
            guard steps >= actsAt else { return false }
            actsAt = steps + 1 + below(12)
            isActing = true
            defer { isActing = false }
            log.append("(meanwhile, at \(steps))")
            let chosen = pick(Act.bag)
            Self.count("during a sync")
            do {
                if moving != nil, !odds.isEmpty, chance(0.3) {
                    if chance(0.5) { try changeOdd() } else { try typeInCopy(member) }
                } else if member.editor != nil, chance(0.1) {
                    // More than a chain holds, on top of what may be on its way
                    try type(member, saves: Chain.maxLength + 5)
                } else {
                    try act(chosen, member)
                }
                try look(member)
            } catch {
                failures.append("\(chosen): \(error)")
            }
            return false
        }
    }

    /// The server gets to some of the requests that nobody waits for any more, in any order.
    private func carriesOutLate(all: Bool = false) {
        while !late.isEmpty, all || Double.random(in: 0..<1, using: &lateness) < 0.3 {
            let (request, member) = late.remove(at: Int.random(in: late.indices, using: &lateness))
            let copied = server.vault(of: account).move?.items ?? [:]
            if request.moved.contains(where: { item in copied[item.name].map { $0.rev != item.rev } == true }) {
                // Known to bring back an old text just before the commit: `SealedMoveLineTests.itemsThatComeLate`
                Self.count("late: left out, an item over another state of it")
                continue
            }
            if request.isCommit, !hasMoved { leavesVersionOne(member) }
            let isTaken = FakeSealedServer.isSuccess(server.carryOut(request))
            let what = request.name == "v2/blobs" ? "a file" : request.step
            say("the server gets to \(what) late\(isTaken ? "" : ", and refuses")", member)
            Self.count("late: \(what)\(isTaken ? "" : ", refused")")
            if request.isCommit, isTaken { isCommitted() }
            if request.name == "v1/sync/push" {
                do { try notesWhatIsTaken() } catch { failures.append("a late push: \(error)") }
            }
        }
    }

    /// What went wrong where nothing can be thrown.
    private(set) var failures: [String] = []

    /// The sync has whoever types save, and is about to store something.
    private func saveUnsaved(_ member: Member) async {
        guard takesTurn(.hook("text is saved")) else { return }
        defer { endsTurn() }
        guard !isActing else { return }
        isActing = true
        defer { isActing = false }
        watch { try copiesAreKept(during: "text is saved") }
        defer { watch { if let mover { try lookAtCopies(of: mover) } } }
        do {
            if try !save(member) { try await saveInNewNote(member) }
            guard line == .busy else { return }
            if chance(0.3), let id = try conflicts(member).first { try await settle(id, member) }
            if chance(0.15) {
                let other = pick(members.filter { $0 !== member })
                say("syncs at the same time", other)
                Self.count("two at once")
                if let outcome = try await syncOnce(other) { try judge(outcome, other) }
                try await follow(other)
                try look(other)
            }
            try look(member)
        } catch {
            failures.append("as text is saved: \(error)")
        }
    }

    private struct Closed: Error {}

    private func sync(_ member: Member, _ how: Line) async throws {
        (line, steps, closesAt, actsAt) = (how, 0, 1 + below(40), 1 + below(20))
        say("syncs\(how == .good ? "" : how == .closes ? ", closed at \(closesAt)" : ", \(how)")", member)
        Self.count("synced: \(how)")
        let outcome = try await hooked(member) { try await syncOnce(member, isLineGood: how == .good || how == .busy) }
        if try !reopens(member), let outcome {
            try judge(outcome, member, isLineBad: how == .bad)
        }
        line = .good
        try await follow(member)
        try look(member)
        guard failures.isEmpty else { throw Trouble(failures.joined(separator: "; ")) }
    }

    /// With all that can happen in the middle.
    private func hooked<Outcome>(_ member: Member, _ run: () async throws -> Outcome) async throws -> Outcome {
        server.change { state in
            state.before = { [unowned self] request in
                acting("before \(request.name)", isRequest: true) {
                    if request.isCommit, !hasMoved {
                        // The copies have just been made
                        if !odds.isEmpty, chance(0.4) { watch { try changeOdd() } }
                        leavesVersionOne(member)
                    }
                    carriesOutLate()
                    let isFirst = line == .bad || steps + 1 == closesAt
                    guard let lost = dropped(member) else { return nil }
                    guard isFirst, !isActing, request.method != "GET", !request.name.hasSuffix("/pull"), Bool.random(using: &lateness) else { return lost }
                    late.append((request, member))
                    return .failure(.timedOut)
                } ?? nil
            }
            state.after = { [unowned self] request, reply in
                acting("after \(request.name)", isRequest: true) {
                    if request.isCommit, FakeSealedServer.isSuccess(reply) { isCommitted() }
                    return dropped(member)
                } ?? nil
            }
        }
        member.device.around.state.withLock { state in
            state.passes = { [unowned self] _ in if acting("something is stored", { pass(member) }) == true { throw Closed() } }
            state.typing = { [unowned self] in await saveUnsaved(member) }
        }
        removing = []
        turns.withLock { turn.hasStopped = false }
        let outcome = try await run()
        server.change { ($0.before, $0.after) = ({ _ in nil }, { _, _ in nil }) }
        member.device.around.state.withLock { $0 = SealedDevice.Around.State() }
        try noteRemovedFiles(member)
        return outcome
    }

    /// Whether the app was closed in the middle. It's open again then.
    private func reopens(_ member: Member) throws -> Bool {
        guard line == .closes, steps >= closesAt else { return false }
        cutOff(member)
        member.device = member.device.reopened()
        return true
    }

    private func dropped(_ member: Member) -> FakeSealedServer.Reply? {
        if pass(member) { return .failure(.networkConnectionLost) }
        return line == .bad && !isActing && chance(0.25) ? .failure(.networkConnectionLost) : nil
    }

    /// Nil before this device has got into the account, and if the sync never got that far.
    private func syncOnce(_ member: Member, isLineGood: Bool = true) async throws -> SealedSyncOutcome? {
        let device = member.device
        let isIn = try device.sync.isJoined()
        // A sync by itself goes on with a joining that was cut short, without the password
        if isIn, try !device.isComparing() || chance(0.6) {
            let outcome = try await lending("a sync") { try await device.syncing() }
            guard life == .replaced, hasMoved, outcome.stop == .needsKey else { return outcome }
            say("is asked for the password, as the account has another key", member)
            Self.count("joined the account's next key")
        }
        if !hasMoved || (!isIn && line != .good && chance(0.2)) {
            let before = server.requests.count
            var failure: (any Error)?
            do { _ = try await lending("a sync") { try await device.service.sync() } } catch { failure = error }
            if hasMoved {
                Self.count("synced as before with an account that has moved")
                let others = server.requests.dropFirst(before).map(\.name).filter { !$0.hasPrefix("v1/") }
                guard others.isEmpty, try !device.sync.isJoined() else { throw Trouble("\(member.name) did more than it used to: \(others)") }
            } else if isLineGood, let failure {
                throw Trouble("version 1 failed: \(failure)")
            }
            return nil
        }
        say(isIn ? "goes on joining" : "joins", member)
        Self.count(isIn ? "went on joining with the password" : "joined: \(line)")
        switch try await lending("joining", { await device.service.join(password: password) }) {
        case .joined(let outcome, let passwordDiffers):
            guard !passwordDiffers, try device.sync.isJoined() else { throw Trouble("\(member.name) joined, but for its password") }
            return outcome
        case .stopped(_, let saysItIsIn, let outcome) where !isLineGood:
            guard try device.sync.isJoined() == saysItIsIn else { throw Trouble("\(member.name) says that it is in: \(saysItIsIn)") }
            return outcome
        case let answer: throw Trouble("\(member.name) can't join: \(answer)")
        }
    }

    /// Another device of somebody's does it, one that isn't among these. So each of them is as it was.
    private func moveAccount() throws {
        say("the account moves")
        for name in chance(0.3) ? server.vault(of: account).old?.names ?? [] : [] where chance(0.15) {
            say("\(name) is left behind")
            Self.count("left behind: a \(name.split(separator: " ")[0])")
            server.vault(of: account) { $0.old?.lose(name) }
            // Then whoever still has it brings it, also if somebody had deleted it and that came too late
            putsBack([name])
        }
        try ends()
        let wrappedKey = try members[0].device.wrapped(with: password)
        try server.vault(of: account) { [items] vault in
            guard let old = vault.old else { return }
            try old.move(into: &vault, with: items, wrappedKey: wrappedKey)
        }
        hasMoved = true
    }

    /// What was lost under version 1 by now is its own affair.
    private func ends() throws {
        texts.goesUnderVersionOne(there: try everyText())
        for member in members {
            let named = try files(member)
            lostFiles.formUnion(try Set(named.inNotes.keys).union(named.inVersions.keys).filter(isNowhere))
        }
        // What version 1 had brought back by then is its own affair
        purges.removeAll { purge in
            let id = String(purge.name.split(separator: " ")[1])
            let isWaiting = members.contains { member in
                member.name == purge.by && (try? member.device.sync.getPendingDeletions().contains { $0.id == id }) == true
            }
            return !isWaiting && server.vault(of: account).old?.has(id) == true
        }
    }

    /// Just before a commit. One that is refused does no harm: the same is done for the next.
    private func leavesVersionOne(_ mover: Member) {
        guard isFromBefore else { return }
        do {
            try ends()
            // The sync that a move begins with has fetched some too
            mover.strays = try files(mover).stored
        } catch { failures.append("at the commit: \(error)") }
    }

    private func isCommitted() {
        guard !hasMoved else { return } // sent again
        hasMoved = true
        say("the account has moved")
        let vault = server.vault(of: account)
        do {
            let old = keys
            keys = try SyncKeys(syncKey: WrappedSyncKey.unwrap(vault.wrappedKey, password: password, userId: account.userId, generation: vault.generation))
            guard keys.keyId == vault.keyId, life == .upgraded || keys.keyId != old.keyId else {
                throw Trouble("the account has another key than it says")
            }
            let isOpen = vault.items.values.contains { ((try? $0.item.sealed.open(with: old)) ?? nil) != nil }
            if life == .replaced, isOpen { throw Trouble("the key before opens something of the new copy") }
            if let mover { try hasCopies(mover) }
        } catch {
            failures.append("the account's new key: \(error)")
        }
    }

    /// One of these moves the account, or goes on with that, whoever had begun it.
    private func moveItself(_ member: Member, _ how: Line) async throws {
        // With copies to make it mostly gets that far, and ends there
        (line, steps, closesAt, actsAt) = (how, 0, 1 + below(odds.isEmpty ? 70 : 400), 1 + below(20))
        stopsAt = chance(odds.isEmpty ? 0.2 : 0.05) ? 1 + below(70) : .max
        let wasMoved = hasMoved
        say("moves the account\(how == .good ? "" : how == .closes ? ", closed at \(closesAt)" : ", \(how)")\(stopsAt == .max ? "" : ", stopped at \(stopsAt)")", member)
        server.change { $0.now += 1_000 }
        let outcome = try await hooked(member) {
            let service = member.device.service
            let purpose: MoveOptions.Purpose = life == .upgraded ? .upgrade : .replaceKey(newPassword: nil)
            let (password, device) = (password, member.device)
            (mover, copied) = (member, 0)
            // Between two moves somebody can have typed in one, on any device
            if !odds.isEmpty { try members.forEach(lookAtCopies) }
            let task = Task {
                await device.agreeing { agreed in
                    await service.runMove(MoveOptions(purpose: purpose, password: password, takeOver: true, agreed: agreed, copyNotes: true))
                }.outcome
            }
            moving = task
            return try await lending("a move") { await task.value }
        }
        try copiesAreKept(during: "the end of a move")
        (moving, mover) = (nil, nil)
        let isStopped = steps >= stopsAt
        stopsAt = .max
        let isClosed = try reopens(member)
        Self.count("moved, \(how): \(isClosed ? "closed" : outcome.said)")
        say("  \(isClosed ? "closed" : outcome.said)", member)
        if !isClosed {
            let isFine = outcome.said == "done: joined" || (!odds.isEmpty && outcome.said.hasPrefix("done: joined")) || (isStopped && outcome.said.contains("cancelled"))
                || (how == .bad && (outcome.said.hasPrefix("stopped") || outcome.said.hasPrefix("done")))
            guard isFine, outcome.asked.isEmpty else { throw Trouble("the move ends with \(outcome.said)") }
        }
        line = .good
        if !hasMoved, !odds.isEmpty {
            if chance(0.5) { try typeInCopy(member) }
            if chance(0.3) { try changeOdd() }
        }
        if !hasMoved, chance(odds.isEmpty ? 0.3 : 0.5), let moveId = try member.device.moveRecord?.moveId {
            let said = try await lending("giving up") { await member.device.service.giveUpMove(moveId) }.said
            guard said == "gaveUp" else { throw Trouble("it can't be given up: \(said)") }
            say("gives the move up", member)
            Self.count("given up")
        }
        guard hasMoved || !wasMoved else { throw Trouble("it's moved no more") }
        try await follow(member)
        try look(member)
        guard failures.isEmpty else { throw Trouble(failures.joined(separator: "; ")) }
    }

    // MARK: - Notes that can't be moved

    private func change(_ index: Int, in old: inout OldAccount, hasFile: Bool) throws {
        odds[index].state += 1
        if hasFile, !odds[index].hasFile {
            odds[index].hasFile = true
            old.plantFile(odds[index].file, try OldAccount.blob("odd"))
        }
        let odd = odds[index]
        let chain = (1...odd.state).reversed().map { SealedDevice.hash("odd \(odd.number) \($0)") }
        let file = try OldAccount.file(odd.file, "\(odd.file).txt")
        try old.plantNote(odd.id, "\(odd.text)\n![f](attachment:\(odd.file))", files: [file], modified: Date().iso8601, chain: chain)
    }

    /// On a device that isn't among these: the note is changed, or its file arrives at last.
    private func changeOdd() throws {
        let (index, device) = (below(odds.count), members[0].device)
        guard !hasMoved else { return }
        if !odds[index].hasFile, chance(copies.isEmpty ? 0.1 : 0.7) {
            say("\(odds[index].file) arrives")
            Self.count("a file came after its note")
            odds[index].hasFile = true
            // Whoever sends a file sends its note again
            let odd = odds[index]
            try device.changeOld { old in
                old.plantFile(odd.file, try OldAccount.blob("odd"))
                old.touch(odd.id)
            }
            if !copies.isEmpty { Self.count("a file came after its note was copied") }
        } else {
            try device.changeOld { try change(index, in: &$0, hasFile: false) }
            say("\(odds[index].id) is changed elsewhere, to \(odds[index].state)")
            Self.count("a note that can't be moved was changed")
        }
    }

    private func typeInCopy(_ member: Member) throws {
        guard let id = try one(member, { copies.contains($0.id) && Self.isEditable($0) }), try leave(member),
              let note = try member.device.notes.get(id: id, key: key) else { return }
        let fields = NoteEditorFields(note: note)
        member.editor = Editor(loaded: fields, fields: fields)
        say("opens the copy \(short(id))", member)
        Self.count("typed in a copy")
        try type(member, saves: 1 + below(2), savesLast: 1)
    }

    private func watch(_ look: () throws -> Void) {
        guard moving != nil, !odds.isEmpty else { return }
        do { try look() } catch { failures.append("\(error)") }
    }

    /// What the device that moves the account has in each copy.
    private func inCopies(of member: Member) throws -> [String: InCopy] {
        let rows = try member.device.read { db in
            try Row.fetchAll(db, sql: """
                SELECT id, content, 1 AS is_note, hash_chain, needs_sync FROM notes
                UNION ALL SELECT note_id, content, 0, NULL, 0 FROM note_versions
                """)
        }
        let made = try member.device.read { try String.fetchSet($0, sql: "SELECT copied_to FROM sealed_move_items WHERE copied_to IS NOT NULL") }
        for id in made.subtracting(copies) { say("\(short(id)) is a copy", member) }
        copies.formUnion(made)
        var all: [String: InCopy] = [:]
        let here = Set(rows.filter { $0["is_note"] == 1 }.map { $0["id"] as String })
        for row in rows where copies.contains(row["id"]) && here.contains(row["id"]) {
            let text = try ChangeVault.opened(row["content"])
            var copy = all[row["id"]] ?? InCopy()
            copy.typed.formUnion(marks(text))
            copy.states.formUnion(Odd.states(in: text))
            if row["is_note"] == 1 {
                copy.isOwn = Odd.states(in: text).isEmpty
                let chain: String? = row["hash_chain"]
                copy.chain = try chain.map { try JSONDecoder().decode([String].self, from: Data($0.utf8)) } ?? []
                copy.isUnsent = row["needs_sync"]
            }
            all[row["id"]] = copy
        }
        return all
    }

    /// The move itself takes nothing out of a copy that somebody typed there, and puts no state of the note over it.
    private func copiesAreKept(during what: String) throws {
        guard let mover else { return }
        let now = try inCopies(of: mover)
        for (id, had) in inCopies[mover.name] ?? [:] {
            let gone = had.typed.subtracting(now[id]?.typed ?? [])
            if !gone.isEmpty, let next = now[id], had.isFollowed(by: next) {
                Self.count("a copy that another device went on with")
                continue
            }
            guard gone.isEmpty else { throw Trouble("the move took \(gone.map(mark)) out of the copy \(short(id)), before \(what)") }
            if had.isOwn, let copy = now[id], !copy.isOwn { throw Trouble("the move wrote over the copy \(short(id)), before \(what)") }
        }
        // That is when to stop, or to close the app: what was copied then meets what happens meanwhile. Also if the copy
        // itself was there already, from a move that was given up
        let count = try mover.device.read { try Int.fetchOne($0, sql: "SELECT COUNT(*) FROM sealed_move_items WHERE copied_to IS NOT NULL") } ?? 0
        if !hasMoved, count > copied {
            let own = try mover.device.read { try String.fetchSet($0, sql: "SELECT copied_to FROM sealed_move_items WHERE copied_to IS NOT NULL") }
            if own.contains(where: { now[$0]?.isOwn == true }) { Self.count("a copy that somebody had written in was found again") }
            if line == .closes { closesAt = steps + 1 + below(3) } else if line == .busy, chance(0.7) { stopsAt = steps + 1 + below(3) }
        }
        copied = count
        // Another device can have made the same copy, which somebody deleted elsewhere
        putsBack(now.keys.filter { inCopies[mover.name]?[$0] == nil }.map { "note \($0)" })
        inCopies[mover.name] = now
    }

    /// Once somebody has done something, or nothing.
    private func lookAtCopies(of member: Member) throws {
        let now = try inCopies(of: member)
        for (id, had) in inCopies[member.name] ?? [:] { givenUpStates.formUnion(had.states.subtracting(now[id]?.states ?? [])) }
        inCopies[member.name] = now
    }

    /// As the account moves: whoever moves it has the last state of each in a copy, with its file if the server had that. It all
    /// goes up as that device joins.
    private func hasCopies(_ mover: Member) throws {
        guard !odds.isEmpty else { return }
        let states = try inCopies(of: mover).values.reduce(into: Set<String>()) { $0.formUnion($1.states) }
        let files = try mover.device.read { db in
            try copies.compactMap { try NoteRecord.fetchOne(db, key: $0) }.flatMap { SyncService.decodeAttachments($0.attachments) }
        }
        for odd in odds {
            guard states.contains(odd.text) || givenUpStates.contains(odd.text) else { throw Trouble("\(odd.text) isn't in any copy") }
            guard odd.hasFile else { continue }
            for file in files where try ChangeVault.opened(file.filename) == "\(odd.file).txt" && !mover.device.files.hasBlob(id: file.data) {
                throw Trouble("a copy lacks \(odd.file), which the server had")
            }
        }
        Self.count("moved with notes that can't be moved")
    }

    /// An honest server is never accused of anything.
    private func judge(_ outcome: SealedSyncOutcome, _ member: Member, isLineBad: Bool = false) throws {
        var held = outcome.heldBack.filter { !Odd.isOne($0.id) }
        if isLineBad {
            // A file whose upload had no answer in three syncs waits for a day, and the user is told
            let waiting = held.filter { $0.kind == HeldBackItem.file && $0.reason == HeldBackItem.connectionLost }
            held.removeAll { item in waiting.contains { $0.id == item.id } }
            if !waiting.isEmpty { member.device.clock.pass(days: 1.01) }
        }
        guard outcome.unverified.isEmpty, held.isEmpty, outcome.lostByServer.isEmpty, outcome.nameless == 0 else {
            throw Trouble("an honest server is accused: \(outcome)")
        }
        guard outcome.failure == nil, outcome.stop == nil || isLineBad else { throw Trouble("a sync stopped: \(outcome)") }
    }

    // MARK: - A run

    /// Everybody goes about their day. One of them may be switched off for most of it.
    func liveOn(steps: Int) async throws {
        let away = chance(0.4) ? pick(members) : nil
        let isBack = 2 + below(steps)
        for chosen in [Act.write, .write, .write, .draw, .search] { try await act(members[0], chosen) }
        for member in members { try await sync(member, .good) }
        var member = members[0]
        let movesAt = steps / 4 + below(steps / 2)
        for step in 0..<steps {
            carriesOutLate()
            if step == movesAt, !hasMoved, !movesItself { try moveAccount() }
            // People stay at a device for a while
            if step == 0 || chance(0.35) { member = pick(members) }
            if member === away, step > 2, step < isBack { member = members.first { $0 !== away }! }
            if !hasMoved, !odds.isEmpty, chance(0.07) { try changeOdd() }
            if movesItself, !hasMoved, step >= movesAt, chance(0.4) {
                try await moveItself(member, pick([.good, .bad, .closes, .closes, .busy, .busy]))
            } else if chance(0.35) {
                try await sync(member, pick([.good, .good, .bad, .closes, .busy, .busy]))
            } else if chance(0.03) {
                try loseDevice(member)
            } else if chance(0.04) {
                try await closeWhileTyping(member, others: members.filter { $0 !== member && $0 !== away })
            } else if chance(0.05) {
                try closeApp(member)
            } else {
                try await act(member)
            }
        }
    }

    /// With something on the screen that isn't saved, mostly typed over what is.
    private func closeApp(_ member: Member) throws {
        if member.editor == nil { try openEditor(member) }
        guard member.editor != nil else { return }
        try type(member, saves: 1 + below(3), savesLast: 0)
        Self.count("the app closed with something not saved")
        say("closes the app", member)
        cutOff(member)
        member.device = member.device.reopened()
        try look(member)
    }

    /// Another device locks or archives the note that is open here, and that comes down as somebody types.
    private func closeWhileTyping(_ member: Member, others: [Member]) async throws {
        guard !others.isEmpty else { return }
        if member.editor == nil { try openEditor(member) }
        try await sync(member, .good)
        guard let id = member.editor?.id else { return }
        let other = pick(others)
        try await sync(other, .good)
        guard let there = try other.device.stored(id), Self.isEditable(there), try !conflicts(other).contains(id) else { return }
        if other.editor?.id == id, try !leave(other) { return }
        let isLocking = chance(0.5)
        say("\(isLocking ? "locks" : "archives") \(short(id))", other)
        if isLocking { try other.device.notes.toggleLock(id: id, key: key) } else { try other.device.notes.archive(id: id, key: key) }
        try await sync(other, .good)

        Self.count("a lock or an archive elsewhere while a page is typed in")
        let at = 1 + below(12)
        steps = 0
        member.device.around.state.withLock { state in
            state.passes = { [unowned self] _ in
                _ = acting("something is stored") {
                    steps += 1
                    guard steps == at else { return }
                    do { try type(member, saves: 1) } catch { failures.append("as somebody types: \(error)") }
                }
            }
            state.typing = { [unowned self] in await saveUnsaved(member) }
        }
        say("syncs as somebody types", member)
        let outcome = try await syncOnce(member)
        member.device.around.state.withLock { $0 = SealedDevice.Around.State() }
        if let outcome { try judge(outcome, member) }
        guard failures.isEmpty else { throw Trouble(failures.joined(separator: "; ")) }
        if steps < at { try type(member, saves: 1) }
        try await follow(member)
        try look(member)
    }

    /// Everybody syncs until nothing is left to do, and settles what was left open. Of the notes that
    /// others deleted, some are taken out of the bin, and some stay there.
    func settleDown() async throws {
        carriesOutLate(all: true)
        if !hasMoved, !movesItself { try moveAccount() }
        for _ in 0..<5 where !hasMoved { try await moveItself(pick(members), .good) }
        for member in members where try !leave(member) {
            try await saveInNewNote(member)
            _ = try leave(member)
        }
        var decided = Set<String>()
        for _ in 0..<10 {
            try await syncAll()
            var isSettled = true
            for member in members {
                for id in try conflicts(member) {
                    isSettled = false
                    // The sync after the one before can have ended it, if both sides were the same by then
                    guard try conflicts(member).contains(id) else {
                        Self.count("a conflict that a sync has ended")
                        continue
                    }
                    try await settle(id, member)
                    try await sync(member, .good)
                }
                for note in try notes(member, { $0.deletedElsewhere && $0.deleted }) where decided.insert("\(member.name) \(note.id)").inserted {
                    Self.count("a note held in the bin")
                    let choice = below(4)
                    guard choice < 2 else { continue }
                    isSettled = false
                    say("\(choice == 0 ? "restores" : "deletes") \(short(note.id)), which is held", member)
                    if choice == 0 {
                        try member.device.notes.restore(id: note.id, key: key)
                        takenBack.insert(note.id)
                    } else {
                        try purge([note.id], member) { try member.device.notes.permanentlyDelete(id: note.id, key: key) }
                    }
                    try await sync(member, .good)
                }
            }
            if isSettled { return }
        }
        throw Trouble("the conflicts never end")
    }

    /// Long enough for everybody to pull the whole account again.
    func aMonthLater() async throws {
        for member in members { member.device.clock.pass(days: 31) }
        try await syncAll()
    }

    private func syncAll() async throws {
        for _ in 0..<8 {
            // A sync doesn't count a file that it sends, and the others are still to fetch that
            let files = serverFiles()
            var isQuiet = true
            for member in members {
                guard let outcome = try await syncOnce(member) else {
                    isQuiet = false
                    try look(member)
                    continue
                }
                try judge(outcome, member)
                try look(member)
                say("syncs at the end: \(outcome.pushed) up, \(outcome.pulled) down", member)
                isQuiet = isQuiet && outcome.pushed + outcome.pulled == 0
            }
            if isQuiet, files == serverFiles() { return }
        }
        throw Trouble("the syncing never ends")
    }

    // MARK: - What is where

    private func marks(sealed text: String) throws -> [Int] {
        if let known = opened[text] { return known }
        let found = marks(try ChangeVault.opened(text))
        opened[text] = found
        return found
    }

    /// Of each note, version and other side of a conflict on this device.
    private func textsHere(_ member: Member) throws -> [(noteId: String, isVersion: Bool, texts: [Int])] {
        let rows = try member.device.read { db in
            (try Row.fetchAll(db, sql: "SELECT id, content FROM notes"), try Row.fetchAll(db, sql: "SELECT note_id, content FROM note_versions"))
        }
        var all = try rows.0.map { (noteId: $0["id"] as String, isVersion: false, texts: try marks(sealed: $0["content"])) }
        all += try rows.1.map { (noteId: $0["note_id"] as String, isVersion: true, texts: try marks(sealed: $0["content"])) }
        for id in try conflicts(member) {
            guard let conflict = try member.device.conflict(id), conflict.serverDeletedForGoodAt == nil else { continue }
            all.append((id, false, marks(conflict.serverContent)))
        }
        return all
    }

    /// For as long as a device has a note, in the bin too, no text leaves that note's history there, whatever anybody
    /// deleted. Nothing excuses that.
    private func keepsHistories(_ member: Member) throws {
        var now: [String: Set<Int>] = [:]
        for (id, isVersion, texts) in try textsHere(member) where isVersion { now[id, default: []].formUnion(texts) }
        let here = Set(try notes(member).map(\.id))
        for (id, had) in histories[member.name] ?? [:] where here.contains(id) {
            let gone = had.subtracting(now[id] ?? [])
            guard gone.isEmpty else { throw Trouble("\(member.name) still has \(short(id)), without \(gone.sorted()) in its history") }
        }
        histories[member.name] = now
    }

    /// What has got into a history has to stay in one, and what was sent has to be in one.
    private func look(_ member: Member) throws {
        try keepsHistories(member)
        for note in try notes(member, { (!$0.needsSync || $0.onlyBinned) && !$0.deletedElsewhere }) where try member.device.sync.isJoined() {
            texts.isSent(try marks(sealed: note.content))
        }
        // An edit that no server has had outlives a deletion
        for note in try notes(member, { !$0.needsSync && $0.deletedElsewhere }) {
            let unsent = texts.unsent(of: try marks(sealed: note.content))
            guard unsent.isEmpty else { throw Trouble("an unsent edit went into the bin for a deletion: \(unsent)") }
        }
        for (id, isVersion, texts) in try textsHere(member) where isVersion { self.texts.isInHistory(texts, of: id) }
        try see(member)
        guard isFromBefore else { return }
        if try !member.device.sync.isJoined() {
            member.strays = try files(member).stored
            for note in try notes(member, { !$0.needsSync && !$0.deletedElsewhere }) { texts.isTaken(try marks(sealed: note.content)) }
        }
        guard !hasMoved else { return }
        try notesWhatIsTaken()
        texts.goesUnderVersionOne(there: try everyText())
    }

    /// Version 1's server has these, whether or not its answer arrives. Once the account has moved, it takes nothing more, and
    /// what is there then is no device's word that version 1 had it.
    private func notesWhatIsTaken() throws {
        guard server.vault(of: account).old != nil else { return }
        for case .note(let note) in try onServer().values { texts.isTaken(marks(note.content)) }
    }

    /// Note what this device has now, to tell later what somebody who deletes it hadn't seen.
    private func see(_ member: Member) throws {
        func add(_ state: String, to name: String) { states[name, default: [:]][member.name, default: []].insert(state) }
        for note in try notes(member) {
            let files = SyncService.decodeAttachments(note.attachments).map(\.id).joined(separator: ",")
            let state = "\(try marks(sealed: note.content)) \(try tags(sealed: note.tags)) \(files) \(note.pinned) \(note.archived) "
                + "\(note.locked) \(note.color ?? "-")"
            let isOnlyBinned = try note.deleted && states["note \(note.id)"]?[member.name]?.contains { $0.hasPrefix(state) } == true
            add("\(state) \(Self.instant(note.modifiedAt))\(isOnlyBinned ? Self.binned : "")", to: "note \(note.id)")
        }
        for search in try member.device.read({ try SavedSearchRepository.SavedSearchRecord.fetchAll($0) }) where !search.deleted {
            add("\(search.displayOrder) \(Self.instant(search.modifiedAt))", to: "search \(search.id)")
        }
    }

    private static let binned = ", only put in the bin"

    private func purged(_ name: String, _ member: Member, other: String? = nil) throws {
        let isIn = try member.device.sync.isJoined()
        let elsewhere = try members.filter { $0 !== member }.flatMap { one in
            try notes(one) { "note \($0.id)" == name && $0.isMarkedUnsent && !$0.isOnlyLacked }
        }
        purges.append(Purge(
            name: name, by: member.name, seen: states[name]?[member.name] ?? [], date: isIn ? nil : Date(), other: other,
            unsentElsewhere: Set(elsewhere.filter { !$0.onlyBinned }.compactMap(\.contentHash)),
            binnedElsewhere: Set(elsewhere.filter(\.onlyBinned).compactMap(\.contentHash)),
            waitingElsewhere: try members.filter { $0 !== member }.flatMap { one in
                let waiting = try conflicts(one)
                return try notes(one) { "note \($0.id)" == name && waiting.contains($0.id) }.map { try marks(sealed: $0.content) }
            },
            chain: try member.device.sync.deletions().first { "\($0.kind) \($0.id)" == name }
                .flatMap { deletion in deletion.token == nil ? nil : deletion.decodedChain }
        ))
    }

    private func tags(sealed text: String) throws -> String {
        if let known = openedTags[text] { return known }
        let found = try CryptoService.decryptStringArray(CryptoService.parseEncryptedJSON(text), key: key).joined(separator: ",")
        openedTags[text] = found
        return found
    }

    private static func instant(_ date: String) -> String { Date(iso8601: date).map { "\($0.timeIntervalSince1970)" } ?? date }

    /// Whatever was deleted before may be there again, and not what is deleted later.
    private func putsBack(_ names: [String]) { purges.removeAll { names.contains($0.name) } }

    private func putsBack(all member: Member) throws {
        putsBack(try notes(member).map { "note \($0.id)" } + member.device.searches.listAll(key: key).map { "search \($0.id)" })
    }

    /// What is in the account though somebody deleted it for good who had seen all that anybody had of it.
    func cameBackForNothing() throws -> [String] {
        let there = try onServer()
        return purges.compactMap { purge in
            let (modifiedAt, chain): (String, [String])
            var isInBin = false
            var text: [Int]?
            switch there[purge.name] {
            case .note(let note):
                if let other = purge.other, note.hashChain.contains(other) {
                    Self.count("allowed: back as the other side of the conflict that it was deleted in")
                    return nil
                }
                (modifiedAt, chain, isInBin, text) = (note.modifiedAt, note.hashChain, note.deleted, marks(note.content))
            case .search(let search) where !search.deleted: (modifiedAt, chain) = (search.modifiedAt, search.hashChain)
            default: return nil
            }
            if let date = purge.date, let modified = Date(iso8601: modifiedAt), modified > date {
                Self.count("allowed: back with a later date than its deletion from before the account moved")
                return nil
            }
            var unseen = (states[purge.name] ?? [:]).values.reduce(into: Set<String>()) { $0.formUnion($1) }.subtracting(purge.seen)
            // The dates decide, and being put in the bin before that is no reason for it to come back
            if purge.date != nil { unseen = unseen.filter { !$0.hasSuffix(Self.binned) } }
            // By row 17 it was put on top of the deletion, whose token is in its chain then, and not its own
            let isOnTop = !purge.unsentElsewhere.isEmpty && purge.chain?.first.map(chain.dropFirst().contains) == true
            if unseen.isEmpty, isOnTop || !purge.unsentElsewhere.isDisjoint(with: chain) {
                Self.count("allowed: back from a device that held it as unsent when it was deleted")
                return nil
            }
            if unseen.isEmpty, let text, purge.waitingElsewhere.contains(text) {
                Self.count("allowed: back from a device where it waited in a conflict when it was deleted")
                return nil
            }
            // Neither was built on the other. A note that is put back over its deletion has that in its chain
            if unseen.isEmpty, isInBin, !purge.binnedElsewhere.isDisjoint(with: chain), let deletion = purge.chain,
               let own = chain.first, let its = deletion.first, !chain.contains(its), !deletion.contains(own) {
                Self.count("allowed: back in the bin from a device that hadn't sent that it was put there")
                return nil
            }
            if unseen.isEmpty { return "\(purge.name), deleted by \(purge.by), who had seen \(purge.seen), and there is \(there[purge.name]!)" }
            Self.count("allowed: back with a change that who deleted it hadn't seen")
            return nil
        }
    }

    private func serverFiles() -> Set<String> {
        let vault = server.vault(of: members[0].device.account)
        return Set(vault.old?.blobs.keys.map(\.self) ?? vault.blobs.keys.map(\.self))
    }

    private func everyText() throws -> Set<Int> {
        var all = Set(try members.flatMap { try textsHere($0).flatMap(\.texts) })
        for body in try onServer().values {
            switch body {
            case .note(let note): all.formUnion(marks(note.content))
            case .version(let version): all.formUnion(marks(version.content))
            case .search, .deletion: break
            }
        }
        return all
    }

    /// Those that are nowhere, and should be somewhere.
    func lostTexts() throws -> [String] {
        let server = try onServer()
        return texts.lost(there: try everyText()) { id in
            guard deleted.contains(id) else { return false }
            if case .deletion? = server["note \(id)"] { return true }
            return takenBack.contains(id)
        }
    }

    /// All that the server has, opened, by name.
    func onServer() throws -> [String: SealedBody] {
        let vault = server.vault(of: account)
        if var old = vault.old {
            odds.forEach { old.lose("note \($0.id)") }
            return try old.bodies(with: items)
        }
        return try vault.items.mapValues { try #require(try $0.item.sealed.open(with: keys)) }
    }

    /// What a device would send of all that it has, but for what never leaves it.
    func bodies(_ member: Member) throws -> [String: SealedBody] {
        let device = member.device
        return try device.read { db in
            var all: [String: SealedBody] = [:]
            for note in try NoteRecord.fetchAll(db) where !Odd.isOne(note.id) {
                all["note \(note.id)"] = note.deletedElsewhere
                    ? .deletion(DeletionBody(deletedAt: "", contentHash: note.contentHash ?? "", hashChain: [], extra: [:]))
                    : try items.outgoing(note).item.open(with: items.keys)
            }
            for version in try NoteVersionRecord.fetchAll(db) where !version.isDeviceLocal && !Odd.isOne(version.noteId) {
                // What is in the bin for another device's deletion has its history here alone
                if case .deletion? = all["note \(version.noteId)"] { continue }
                all["version \(version.versionKey)"] = try items.outgoing(version).item.open(with: items.keys)
            }
            for search in try SavedSearchRepository.SavedSearchRecord.fetchAll(db) {
                all["search \(search.id)"] = try items.outgoing(search).item.open(with: items.keys)
            }
            return all
        }
    }

    /// Where the files that something names are kept here, by id: those of notes, and those of old
    /// versions, which are fetched when somebody asks for them, or of notes that are in the bin for
    /// another device's deletion. And all that are stored.
    func files(_ member: Member) throws -> (inNotes: [String: String], held: [String: String], inVersions: [String: String], stored: Set<String>) {
        try member.device.read { db in
            func named(_ sql: String) throws -> [String: String] {
                Dictionary(try String.fetchAll(db, sql: sql).flatMap(SyncService.decodeAttachments).map { ($0.id, $0.data) }) { $1 }
            }
            let isOurs = "NOT LIKE 'odd-%'"
            return (
                try named("SELECT attachments FROM notes WHERE deleted_elsewhere = 0 AND id \(isOurs)"),
                try named("SELECT attachments FROM notes WHERE deleted_elsewhere = 1 AND id \(isOurs)"),
                try named("""
                    SELECT attachments FROM note_versions WHERE note_id \(isOurs)
                    UNION ALL SELECT attachments FROM notes WHERE deleted_elsewhere = 1 AND id \(isOurs)
                    """),
                Set(try String.fetchAll(db, sql: "SELECT id FROM attachments WHERE id \(isOurs)"))
            )
        }
    }

    /// Neither on a device nor on the server.
    private func isNowhere(_ file: String) throws -> Bool {
        try !serverFiles().contains(file) && !members.contains { try storedFiles($0).contains(file) }
    }

    /// Take a file out of its note. During a sync it can be one that no version named, and that went with it.
    private func remove(_ file: String, of noteId: String, _ member: Member, _ change: () throws -> Void) throws {
        let isInVersion = try files(member).inVersions[file] != nil
        let had = try storedFiles(member).contains(file)
        try change()
        if isActing, had, !isInVersion, try isNowhere(file) { removing.append((file, noteId)) }
        // Two devices' copies of a note that couldn't be moved name one file, and the first was made before the file had arrived
        if had, try isNowhere(file), try members.contains(where: { try $0 !== member && files($0).inNotes[file] != nil }) { deletedFiles.insert(file) }
    }

    /// Those of the sync that has ended. A version that names one now was made after it had gone, from what
    /// was sealed before.
    private func noteRemovedFiles(_ member: Member) throws {
        for (file, noteId) in removing where try isNowhere(file) {
            let versions = try member.device.history(noteId).filter {
                SyncService.decodeAttachments($0.attachments).contains { $0.id == file }
            }
            for version in versions { removedFiles[file, default: []].insert(version.versionKey) }
        }
        removing = []
    }

    /// Whether nothing here names the file but those versions.
    func isOnlyInVersionsMadeAsItWasRemoved(_ file: String, on member: Member) throws -> Bool {
        guard let versions = removedFiles[file] else { return false }
        return try member.device.read { db in
            func named(_ attachments: String) -> Bool { SyncService.decodeAttachments(attachments).contains { $0.id == file } }
            return try !NoteRecord.fetchAll(db).contains { named($0.attachments) }
                && NoteVersionRecord.fetchAll(db).allSatisfy { !named($0.attachments) || versions.contains($0.versionKey) }
        }
    }

    // MARK: - Chains

    /// A note whose chain is full in a backup, and lacks the state that the server had by then, though the
    /// device had sent it: more was saved than a chain holds while that was on its way up. The device knows
    /// what was taken, and sends it in the chain all the same. Its backup only has the chain.
    struct ChainBehind {
        let contentHash: String
        let lacking: String
    }

    private func chainsBehind(_ member: Member) throws -> [String: ChainBehind] {
        let there = try onServer()
        return try notes(member) { !$0.deletedElsewhere }.reduce(into: [:]) { all, record in
            guard case .note(let taken)? = there["note \(record.id)"], let own = record.contentHash, let stored = record.hashChain,
                  case let chain = try JSONDecoder().decode([String].self, from: Data(stored.utf8)),
                  chain.count == Chain.maxLength, !chain.contains(taken.contentHash),
                  try member.device.history(record.id).contains(where: { $0.contentHash == taken.contentHash }) else { return }
            all[record.id] = ChainBehind(contentHash: own, lacking: taken.contentHash)
        }
    }

    /// Whether the two are the same but for the one entry that this device's backup lacked: it was made
    /// with that revision, and nothing has been changed since. A chain that is full is a hint, not a proof.
    func isBehindForItsBackup(_ here: NoteBody, _ there: NoteBody, on member: Member) -> Bool {
        guard let behind = behind[member.name]?[here.id], here.contentHash == behind.contentHash,
              here.hashChain.count == Chain.maxLength, there.hashChain.count == Chain.maxLength,
              there.hashChain.contains(behind.lacking), !here.hashChain.contains(behind.lacking) else { return false }
        var same = there
        same.hashChain = here.hashChain
        return here == same && there.hashChain.filter { $0 != behind.lacking } == Array(here.hashChain.dropLast())
    }

    /// By the ids that notes and versions name them by.
    private func storedFiles(_ member: Member) throws -> Set<String> {
        let files = try files(member)
        return Set(files.inNotes.merging(files.inVersions) { $1 }.filter { files.stored.contains($1) }.keys)
    }

    /// Every row of the vault but its files, to compare.
    func dump(_ member: Member) throws -> [String: [Row]] {
        try member.device.read { db in
            let tables = try String.fetchAll(db, sql: "SELECT name FROM sqlite_master WHERE type = 'table' AND name NOT LIKE 'sqlite_%' AND name != 'attachments'")
            return try Dictionary(uniqueKeysWithValues: tables.map { ($0, try Row.fetchAll(db, sql: "SELECT * FROM \($0)")) })
        }
    }
}
