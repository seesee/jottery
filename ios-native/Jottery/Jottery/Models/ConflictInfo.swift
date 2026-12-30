import Foundation

/// Holds both local and server versions of a conflicting note for resolution.
/// Decrypted content is stored for display; raw encrypted server data is stored for applying resolutions.
/// Kept across launches by `ConflictRepository`, so a field added later has to be optional.
struct ConflictInfo: Identifiable, Sendable, Codable {
    let id: String  // noteId

    // Decrypted for display
    var localContent: String
    var localTags: [String]
    var localModifiedAt: String
    var localAttachments: [AttachmentRef]

    var serverContent: String
    var serverTags: [String]
    let serverModifiedAt: String

    // Encrypted server data for applying "Keep Server" / "Keep Both"
    var serverEncryptedContent: String
    var serverEncryptedTags: [String]
    let serverVersion: Int
    var serverAttachments: [AttachmentRef]
    let serverPinned: Bool
    let serverSyntaxLanguage: String?
    let serverWordWrap: Bool?
    let serverShowPreview: Bool?
    let serverContentHash: String?
    let serverParentHash: String?
    let serverHashChain: [String]?
    // Nil when the server didn't say, and the local value then stands.
    var serverArchived: Bool?
    var serverArchivedAt: String?
    var serverLocked: Bool?
    var serverLockedAt: String?
    var serverColor: String?
    var serverDeleted: Bool?
    var serverDeletedAt: String?
    /// When another device deleted the note for good, or a time no later than that,
    /// if the server has said so since. `serverDeleted` only means that its copy was
    /// in the bin.
    var serverDeletedForGoodAt: String?
    /// Fields of the server's body this client doesn't know. Only sealed sync has any.
    var serverExtra: BodyExtra?
    var serverCreatedAt: String?
    /// The key id of the sealed account whose server the other side came from, whole. Only
    /// sealed sync sets it. If that side is a deletion, `serverDeletedForGoodAt` is set, the
    /// hash and chain are the deletion's, and the rest is the last copy there was.
    var serverKeyId: String?
    /// The account's generation then, set with it.
    var serverGeneration: Int?
    /// The version both sides came from, if the server found one that opens.
    var ancestor: ConflictAncestor?

    /// Whether the two sides have different drawings, and both can be read, so that
    /// keeping the drawings of both is worth offering.
    var offersBothDrawings = false

    // A side that failed to decrypt. Its content above is empty, and is never
    // to be shown, kept or copied as if it were the note.
    var localUnreadable = false
    var serverUnreadable = false

    /// Whether `strategy` could only be carried out by taking what can't be read.
    func allows(_ strategy: ConflictResolutionStrategy) -> Bool {
        switch strategy {
        case .keepLocal: return !localUnreadable || serverUnreadable
        case .keepServer: return !serverUnreadable
        case .keepBoth, .keepBothDrawings: return !localUnreadable && !serverUnreadable
        }
    }
}

enum ConflictResolutionError: Error, Equatable {
    /// The choice depends on a side of the conflict that failed to decrypt.
    case unreadable
    /// The editor holds an edit to the note that couldn't be saved.
    case unsavedEdit
}

enum ConflictResolutionStrategy: Sendable {
    case keepLocal
    case keepServer
    case keepBoth
    /// Keep Mine, with what the server did to the note's drawings applied to it.
    case keepBothDrawings
}
