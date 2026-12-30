import CryptoKit
import Foundation
import GRDB

extension NoteRepository {

    enum ReplaceAttachmentError: Error, Equatable {
        /// The note is gone, or in the bin.
        case noteNotFound
        case noteLocked
        case noteArchived
        case attachmentNotFound
    }

    /// Put new contents in place of one of a note's attachments, under a new id,
    /// and move the references in its text to that id. An edit like any other
    /// (see `recordChange`). Returns the new reference, its filename encrypted, and
    /// the id it replaced as the note had it: `attachmentId` may be in another case.
    ///
    /// One transaction, so it all happens or none does. The state being replaced
    /// goes into history first, and the old blob stays because that needs it.
    ///
    /// A locked or archived note is refused, as on the web. A sync can make it
    /// either while its drawing is being edited, so the caller must then keep
    /// what was drawn somewhere else.
    func replaceAttachment(
        noteId: String, attachmentId: String, data: Data, filename: String, mimeType: String, key: SymmetricKey
    ) throws -> (new: AttachmentRef, replacedId: String) {
        // Before the transaction, as encrypting a large file takes a while.
        let (new, blob) = try AttachmentRepository.seal(data, filename: filename, mimeType: mimeType, key: key)

        let replacedId = try db.dbPool.write { db in
            var replacedId: String?
            try recordChange(id: noteId, key: key, keepingAs: { _ in "pre-replace" }, in: db) { record, _ in
                guard !record.deleted else { throw ReplaceAttachmentError.noteNotFound }
                guard !record.locked else { throw ReplaceAttachmentError.noteLocked }
                guard !record.archived else { throw ReplaceAttachmentError.noteArchived }
                var refs = try JSONDecoder().decode([AttachmentRef].self, from: Data(record.attachments.utf8))
                guard let index = refs.firstIndex(where: { $0.id == attachmentId })
                    ?? refs.firstIndex(where: { $0.id.lowercased() == attachmentId.lowercased() }) else {
                    throw ReplaceAttachmentError.attachmentNotFound
                }
                let oldId = refs[index].id
                replacedId = oldId
                try AttachmentRepository.storeBlob(
                    id: new.data, mimeType: new.mimeType, size: new.size, data: blob, uploaded: false, in: db
                )

                refs[index] = new
                record.attachments = String(decoding: try JSONEncoder().encode(refs), as: UTF8.self)
                let content = NoteCombining.content(
                    try CryptoService.decryptText(CryptoService.parseEncryptedJSON(record.content), key: key),
                    followingCopies: [oldId: new.id]
                )
                record.content = try CryptoService.serializeEncryptedJSON(CryptoService.encryptText(content, key: key))
                // As `update` does.
                record.version = max(record.version, 1)
            }
            guard let replacedId else { throw ReplaceAttachmentError.noteNotFound }
            return replacedId
        }
        return (new, replacedId)
    }
}
