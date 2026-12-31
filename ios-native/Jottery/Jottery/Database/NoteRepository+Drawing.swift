import CryptoKit
import Foundation
import GRDB

extension NoteRepository {

    /// Change a note's text and its attachment list together: an edit like any other
    /// (see `recordChange`), with the note as it was put into history first. One
    /// transaction, with the new attachment's file, so it all happens or none does.
    ///
    /// The list is as stored, with filenames encrypted. A locked, archived or
    /// binned note is refused, as by `replaceAttachment`.
    func editTextAndAttachments(
        noteId: String,
        storing new: (ref: AttachmentRef, blob: Data)? = nil,
        key: SymmetricKey,
        _ change: (_ content: String, _ attachments: [AttachmentRef]) -> (content: String, attachments: [AttachmentRef])
    ) throws {
        try db.dbPool.write { db in
            let changed = try recordChange(
                id: noteId, key: key, keepingAs: { _ in "pre-replace" }, in: db
            ) { record, _ in
                guard !record.deleted else { throw ReplaceAttachmentError.noteNotFound }
                guard !record.locked else { throw ReplaceAttachmentError.noteLocked }
                guard !record.archived else { throw ReplaceAttachmentError.noteArchived }

                let refs = try JSONDecoder().decode([AttachmentRef].self, from: Data(record.attachments.utf8))
                let content = try CryptoService.decryptText(CryptoService.parseEncryptedJSON(record.content), key: key)
                if let new {
                    try AttachmentRepository.storeBlob(
                        id: new.ref.data, mimeType: new.ref.mimeType, size: new.ref.size, data: new.blob,
                        uploaded: false, in: db
                    )
                }

                let changed = change(content, refs)
                record.attachments = String(decoding: try JSONEncoder().encode(changed.attachments), as: UTF8.self)
                record.content = try CryptoService.serializeEncryptedJSON(
                    CryptoService.encryptText(changed.content, key: key)
                )
                // As `update` does.
                record.version = max(record.version, 1)
            }
            guard changed != nil else { throw ReplaceAttachmentError.noteNotFound }
        }
    }
}
