import Foundation

/// Attachment reference (metadata only — data lives in blob store or sync payload).
struct AttachmentRef: Codable, Identifiable, Equatable, Hashable {
    let id: String
    var filename: String       // Encrypted when stored, decrypted in memory
    var mimeType: String
    var size: Int
    var data: String           // Reference ID to encrypted blob store
    var thumbnailData: String? // Optional thumbnail reference
    /// As `NoteRecord.extra`: always encrypted, in memory too. An attachment keeps it
    /// wherever it goes, but today's sync neither sends nor takes it.
    var extra: String?

    /// The reference that a copy of the file gets, stored as `newId`. Without a
    /// thumbnail, which would name the original's blob.
    func copied(to newId: String) -> AttachmentRef {
        AttachmentRef(
            id: newId, filename: filename, mimeType: mimeType, size: size, data: newId, thumbnailData: nil, extra: extra
        )
    }
}

extension AttachmentRef {
    /// Another client may come to write `extra` another way, which mustn't cost the note.
    init(from decoder: Decoder) throws {
        let container = try decoder.container(keyedBy: CodingKeys.self)
        self.init(
            id: try container.decode(String.self, forKey: .id),
            filename: try container.decode(String.self, forKey: .filename),
            mimeType: try container.decode(String.self, forKey: .mimeType),
            size: try container.decode(Int.self, forKey: .size),
            data: try container.decode(String.self, forKey: .data),
            thumbnailData: try container.decodeIfPresent(String.self, forKey: .thumbnailData),
            extra: (try? container.decodeIfPresent(String.self, forKey: .extra)) ?? nil
        )
    }
}

extension [AttachmentRef] {
    /// As today's sync has them, on the way out and on the way in.
    var withoutExtra: [AttachmentRef] {
        map { ref in
            var plain = ref
            plain.extra = nil
            return plain
        }
    }
}
