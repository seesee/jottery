import CryptoKit
import Foundation
import GRDB

@testable import Jottery

/// Everything in a vault that a person would miss, opened, so that two can be compared: of two
/// devices, of one before and after, or of a device and its server.
struct VaultLook: Equatable, Sendable {
    /// What an item says, without what only a sync goes by.
    enum Content: Hashable, Sendable {
        case note(Note)
        case version(Version)
        case search(Search)
        case deletion(String)
    }

    struct Note: Hashable, Sendable {
        var id, content: String
        var tags, files: [String]
        var deleted, pinned, archived, locked, wordWrap: Bool
        var color, language: String?

        /// The same in its history.
        var asVersion: Version { Version(noteId: id, content: content, tags: tags, files: files) }
    }

    struct Version: Hashable, Sendable {
        var noteId, content: String
        var tags, files: [String]
    }

    struct Search: Hashable, Sendable { var id, name, query: String }

    var notes: [String: Note] = [:]
    /// Without those that never leave the device.
    var versions: [String: Version] = [:]
    var ownVersions: [Version] = []
    var searches: [String: Search] = [:]
    /// What is in each stored file, by the id that it's stored under.
    var files: [String: String] = [:]
    /// Of notes and searches deleted for good, as "kind id".
    var deletions: Set<String> = []
    /// The other side of each conflict that waits, or "deleted".
    var conflicts: [String: String] = [:]
}

extension VaultLook {
    init(_ device: SealedDevice) throws {
        let key = SealedDevice.key
        func names(_ attachments: String) throws -> [String] {
            try SyncService.decodeAttachments(attachments).map { try ChangeVault.opened($0.filename) }
        }
        try self.init(device.read { db in
            var look = VaultLook()
            for note in try NoteRecord.fetchAll(db) {
                look.notes[note.id] = Note(
                    id: note.id, content: try ChangeVault.opened(note.content),
                    tags: try NoteRepository.decryptTags(note.tags, key: key), files: try names(note.attachments),
                    deleted: note.deleted, pinned: note.pinned, archived: note.archived, locked: note.locked,
                    wordWrap: note.wordWrap, color: note.color, language: note.syntaxLanguage
                )
            }
            for version in try NoteVersionRecord.fetchAll(db) {
                let one = Version(
                    noteId: version.noteId, content: try ChangeVault.opened(version.content),
                    tags: try NoteRepository.decryptTags(version.tags, key: key), files: try names(version.attachments)
                )
                if version.isDeviceLocal { look.ownVersions.append(one) } else { look.versions[version.versionKey] = one }
            }
            for search in try SavedSearchRepository.SavedSearchRecord.fetchAll(db) where !search.deleted {
                look.searches[search.id] = Search(
                    id: search.id, name: try ChangeVault.opened(search.name), query: try ChangeVault.opened(search.query)
                )
            }
            for file in try Row.fetchAll(db, sql: "SELECT id, data FROM attachments") {
                let sealed = try CryptoService.parseEncryptedJSON(String(decoding: file["data"] as Data, as: UTF8.self))
                look.files[file["id"]] = String(decoding: try CryptoService.decrypt(sealed, key: key), as: UTF8.self)
            }
            look.deletions = Set(try DeletionRecord.fetchAll(db).map { "\($0.kind) \($0.id)" })
            for id in try String.fetchAll(db, sql: "SELECT note_id FROM note_sync_metadata WHERE conflict_data IS NOT NULL") {
                guard let conflict = try ConflictRepository.stored(noteId: id, key: key, in: db) else { continue }
                look.conflicts[id] = conflict.serverDeletedForGoodAt == nil ? conflict.serverContent : "deleted"
            }
            return look
        })
    }

    private init(_ look: VaultLook) { self = look }

    /// Every text that is anywhere here.
    var texts: Set<String> {
        Set(notes.values.map(\.content) + versions.values.map(\.content) + ownVersions.map(\.content) + conflicts.values)
    }
}

extension VaultLook.Content {
    /// `id`: a deletion doesn't say what it's of.
    init(_ body: SealedBody, id: String) {
        self = switch body {
        case .note(let note): .note(VaultLook.Note(
            id: note.id, content: note.content, tags: note.tags, files: note.attachments.map(\.filename),
            deleted: note.deleted, pinned: note.pinned, archived: note.archived, locked: note.locked,
            wordWrap: note.wordWrap ?? true, color: note.color, language: note.syntaxLanguage ?? NoteType.fallback
        ))
        case .version(let version): .version(VaultLook.Version(
            noteId: version.noteId, content: version.content, tags: version.tags, files: version.attachments.map(\.filename)
        ))
        case .search(let search): .search(VaultLook.Search(id: search.id, name: search.name, query: search.query))
        case .deletion: .deletion(id)
        }
    }
}
