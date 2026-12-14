import CryptoKit
import Foundation
import Testing

@testable import Jottery

/// A TUI export holds the recycle bin too, marked `deleted: true`. Importing it
/// must not bring those notes back as live notes (parity-01).
struct ImportDeletedTests {

    private func makeServices() throws -> (NoteRepository, AttachmentRepository, SymmetricKey) {
        let dir = FileManager.default.temporaryDirectory
            .appendingPathComponent("jottery-import-deleted-tests-\(UUID().uuidString)", isDirectory: true)
        try FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
        let db = try DatabaseManager(path: dir.appendingPathComponent("test.db").path)
        let noteRepo = NoteRepository(db: db, versionRepo: VersionRepository(db: db))
        return (noteRepo, AttachmentRepository(db: db), SymmetricKey(data: Data(repeating: 7, count: 32)))
    }

    /// As `jottery export` writes it: every note has `deleted`, and a binned
    /// one has `deletedAt`.
    private let json = """
    {
      "version": "1.0",
      "exportDate": "2026-12-01T10:00:00Z",
      "notes": [
        {
          "id": "live-note", "createdAt": "2026-11-01T10:00:00Z", "modifiedAt": "2026-11-01T10:00:00Z",
          "content": "still here", "tags": [], "attachments": [], "pinned": false,
          "deleted": false
        },
        {
          "id": "binned-note", "createdAt": "2026-11-01T10:00:00Z", "modifiedAt": "2026-11-02T10:00:00Z",
          "content": "thrown away", "tags": [], "attachments": [], "pinned": false,
          "deleted": true, "deletedAt": "2026-11-02T10:00:00Z"
        }
      ]
    }
    """

    @Test func aDeletedEntryIsSkipped() throws {
        let (noteRepo, attachmentRepo, key) = try makeServices()

        let result = try ImportService.importNotes(
            ImportService.parse(Data(json.utf8)), strategy: .replace,
            noteRepo: noteRepo, attachmentRepo: attachmentRepo, key: key
        )

        #expect(result.imported == 1)
        #expect(result.skipped == 1)
        #expect(try noteRepo.getRaw(id: "live-note") != nil)
        #expect(try noteRepo.getRaw(id: "binned-note") == nil)
    }

    @Test func aDeletedEntryIsSkippedReadingFromAFile() throws {
        let (noteRepo, attachmentRepo, key) = try makeServices()
        let url = FileManager.default.temporaryDirectory.appendingPathComponent("deleted-\(UUID().uuidString).json")
        try Data(json.utf8).write(to: url)
        defer { try? FileManager.default.removeItem(at: url) }

        let result = try ImportService.importNotes(
            from: ImportService.open(url), strategy: .merge,
            noteRepo: noteRepo, attachmentRepo: attachmentRepo, key: key
        )

        #expect(result.imported == 1)
        #expect(result.skipped == 1)
        #expect(try noteRepo.getRaw(id: "binned-note") == nil)
    }
}
