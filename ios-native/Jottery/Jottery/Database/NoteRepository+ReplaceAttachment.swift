import CryptoKit
import Foundation
import GRDB

extension NoteRepository {

    enum ReplaceAttachmentError: Error, Equatable {
        /// The note is gone, or in the bin.
        case noteNotFound
        case noteLocked
        case attachmentNotFound
    }

    /// Put new contents in place of one of a note's attachments, under a new id,
    /// and move the references in its text to that id. An edit like any other
    /// (see `stampEdit`). Returns the new reference, its filename encrypted.
    ///
    /// One transaction, so it all happens or none does. The state being replaced
    /// goes into history first, and the old blob stays because that needs it.
    ///
    /// An archived note is accepted, though the editor won't change one: a sync
    /// can archive a note while its drawing is being edited, and refusing would
    /// strand the unsaved ink. Whether to open an archived note for editing is
    /// the caller's decision.
    func replaceAttachment(
        noteId: String, attachmentId: String, data: Data, filename: String, mimeType: String, key: SymmetricKey
    ) throws -> AttachmentRef {
        // Before the transaction, as encrypting a large file takes a while.
        let (new, blob) = try AttachmentRepository.seal(data, filename: filename, mimeType: mimeType, key: key)

        try db.dbPool.write { db in
            guard var record = try NoteRecord.fetchOne(db, key: noteId), !record.deleted else {
                throw ReplaceAttachmentError.noteNotFound
            }
            guard !record.locked else { throw ReplaceAttachmentError.noteLocked }
            var refs = try JSONDecoder().decode([AttachmentRef].self, from: Data(record.attachments.utf8))
            guard let index = refs.firstIndex(where: { $0.id == attachmentId }) else {
                throw ReplaceAttachmentError.attachmentNotFound
            }
            try VersionRepository.createVersion(from: record, reason: "pre-replace", in: db)
            try AttachmentRepository.storeBlob(
                id: new.data, mimeType: new.mimeType, size: new.size, data: blob, uploaded: false, in: db
            )

            refs[index] = new
            record.attachments = String(decoding: try JSONEncoder().encode(refs), as: UTF8.self)
            let content = NoteCombining.content(
                try CryptoService.decryptText(CryptoService.parseEncryptedJSON(record.content), key: key),
                followingCopies: [attachmentId: new.id]
            )
            record.content = try CryptoService.serializeEncryptedJSON(CryptoService.encryptText(content, key: key))
            // As `update` does.
            record.version = max(record.version, 1)
            try stampEdit(&record, key: key)
            try record.update(db)
        }
        return new
    }
}
