import Foundation

// What version 2 of the sync protocol answers (docs/sync-protocol.md, "Version 2"). The
// server isn't trusted, so a reply is checked as it's read: a field that is missing, of the
// wrong type or out of bounds makes it unreadable. Fields this client doesn't know don't.

/// Why a request to version 2 failed. No case holds what was sent, what came back or a key,
/// so one can be logged and shown.
enum SealedSyncError: Error, Equatable, Sendable {
    /// 409: the account isn't `ready` at the generation and key id of this client. Read the
    /// vault again.
    case vaultChanged
    /// 409: the wrapped key was written meanwhile.
    case keyChanged
    /// 409: another device is moving the account.
    case moveInProgress(SealedMover)
    /// 409: this device holds that move no more. Read the vault before anything of it is forgotten.
    case moveLost
    /// 409, to a commit: something in the copy in use has changed since it was read.
    case copyChanged
    /// 409, to a commit: the new copy lacks something, and the server may say what.
    case copyIncomplete(AbsentNames?)
    /// 507: nothing was stored. Deletions still go, in a push of their own.
    case storageQuotaExceeded
    /// 403: the operator lets no account in yet.
    case sealedSyncOff
    /// The API key works, but the server has no version 2.
    case oldServer
    /// 401, on the routes of version 1 too: the device has to be registered again.
    case revoked
    /// 403: the account is deactivated or not approved. Its credentials stay.
    case disabled
    /// 400: a fault of this client's, as the server sees it.
    case badRequest
    /// Not sent: a name that no address can hold, or something that can't be written or sealed.
    case notSendable
    /// 404: no such item or file. For a file that isn't a removed attachment: another
    /// device may still be sending it.
    case notFound
    /// 413.
    case tooLarge
    /// 503 or 429: wait this many seconds.
    case busy(retryAfter: TimeInterval)
    /// The server gave up (408, which says how long to wait), or this client did.
    case timedOut(retryAfter: TimeInterval?)
    /// No connection was made, or there's none any more.
    case offline
    /// The connection ended before the reply had come. A file far over the account's limit ends
    /// this way too, not as `tooLarge`: the server answers and closes while it's still being sent.
    case connectionLost
    /// The server couldn't prove who it is, or the address isn't allowed without TLS.
    case insecureConnection
    /// 500 and its like, also a proxy's 502 and 504.
    case serverFault(status: Int)
    /// Any other status, a redirect among them.
    case unexpected(status: Int)
    /// It answered, but not as the protocol says.
    case unreadableReply
    /// More came than this client will hold.
    case replyTooLarge
    /// The server sent a file that isn't the one asked for, or was altered.
    case unverifiedFile
    /// `stop()`, or the task was cancelled.
    case cancelled
    case badAddress

    /// Whether the server may have done what was asked all the same. Every request of this
    /// client's can be sent again safely.
    var mayHaveTakenEffect: Bool {
        switch self {
        case .timedOut, .offline, .connectionLost, .serverFault, .unreadableReply, .replyTooLarge, .cancelled: true
        default: false
        }
    }
}

/// The device that moves an account, as the server says it.
struct SealedMover: Equatable, Sendable {
    /// Fit to show. Nil if it has been removed.
    let device: String?
    let lastActivity: Date?

    init(device: String?, lastActivity: String?) {
        self.device = device.flatMap(SyncValidation.displayName)
        self.lastActivity = lastActivity.flatMap { Date(iso8601: $0) }
    }
}

/// What the vault holds and a new copy of it lacks, as the server says it. Printing one only counts them.
struct AbsentNames: Equatable, Sendable, CustomStringConvertible, CustomDebugStringConvertible, CustomReflectable {
    let items: [ItemKey]
    let files: [String]

    var description: String { "AbsentNames(\(items.count) items, \(files.count) files)" }
    var debugDescription: String { description }
    var customMirror: Mirror { Mirror(self, children: ["items": items.count, "files": files.count]) }
}

enum SealedRules {
    static let maxPushItems = 1_000
    /// Of a page of what has arrived in a new copy, and of what a commit's refusal names.
    static let maxListed = 2_000
    static let maxAbsent = 1_000
    static let maxPageItems = 500
    static let maxMissingBlobs = 1_000
    static let minSealedBytes = 29
    /// Of an item's ancestors together, and of its files.
    static let maxListBytes = 1024 * 1024
    static let maxWrappedKeyBytes = 8_192
    static let userIdBytes = 36

    static func isId(_ id: String) -> Bool { isShortText(id) }

    static func isShortText(_ text: String) -> Bool {
        (1...200).contains(text.utf8.count) && !text.unicodeScalars.contains { $0.properties.generalCategory == .control }
    }

    /// A name or a place that only the server reads anything into.
    static func isOpaque(_ text: String) -> Bool { !text.isEmpty && SyncValidation.opaqueToken(text) != nil }

    static func isKind(_ kind: String) -> Bool {
        (1...20).contains(kind.utf8.count)
            && kind.utf8.allSatisfy { (UInt8(ascii: "a")...UInt8(ascii: "z")).contains($0) }
    }

    /// Of a revision, and of a key id.
    static func isRev(_ rev: String) -> Bool {
        rev.utf8.count == 22 && rev.utf8.allSatisfy { byte in
            switch byte {
            case UInt8(ascii: "0")...UInt8(ascii: "9"), UInt8(ascii: "A")...UInt8(ascii: "Z"),
                 UInt8(ascii: "a")...UInt8(ascii: "z"), UInt8(ascii: "-"), UInt8(ascii: "_"): true
            default: false
            }
        }
    }

    /// What storing an item takes, as the server counts it, which its limits go by.
    static func countedSize(of item: SealedItem) -> Int {
        let ancestors = item.ancestors.isEmpty ? 2 : 25 * item.ancestors.count + 1
        guard !item.gone else { return item.data.count + ancestors }
        let link = userIdBytes + item.kind.utf8.count + item.id.utf8.count
        // By bytes, as the server compares them
        let files = Set(item.blobs.map { Data($0.utf8) })
        return item.data.count + ancestors + files.reduce(0) { $0 + 2 * (link + $1.count) }
    }
}

/// An item's kind and id, compared by their bytes.
struct ItemKey: Hashable, Sendable {
    let kind, id: String

    static func == (lhs: ItemKey, rhs: ItemKey) -> Bool {
        lhs.kind.hasSameBytes(as: rhs.kind) && lhs.id.hasSameBytes(as: rhs.id)
    }

    func hash(into hasher: inout Hasher) {
        hasher.combine(Data(kind.utf8))
        hasher.combine(Data(id.utf8))
    }
}

// MARK: - The vault

/// Where the account stands. Printing one doesn't show the wrapped key.
struct SealedVault: Sendable {
    enum State: String, Sendable, Decodable { case legacy, empty, ready }

    struct Move: Sendable, Equatable {
        /// The device doing it, fit to show. Nil if it has been removed.
        let device: String?
        let startedAt, lastActivity: String
        /// Whether that's this device.
        let mine: Bool
    }

    /// What there is once an account is `ready`.
    struct Key: Sendable {
        let id: String
        /// Encrypted under the user's password (`WrappedSyncKey`).
        let wrapped: String
        /// Opaque.
        let updatedAt: String
    }

    let state: State
    let generation: Int
    /// Nil unless `state` is `ready`.
    let key: Key?
    let move: Move?
    /// Whether the server accepts a first key or a move at present.
    let sealedSync: Bool
}

extension SealedVault.Key: CustomStringConvertible, CustomDebugStringConvertible, CustomReflectable {
    var description: String { "Key(id: \(id))" }
    var debugDescription: String { description }
    var customMirror: Mirror { Mirror(self, children: ["id": id]) }
}

extension SealedVault: Decodable {
    private enum CodingKeys: String, CodingKey {
        case state, generation, keyId, wrappedKey, keyUpdatedAt, move, sealedSync
    }

    init(from decoder: Decoder) throws {
        let fields = try decoder.container(keyedBy: CodingKeys.self)
        state = try fields.decode(State.self, forKey: .state)
        generation = try fields.decode(Int.self, forKey: .generation)
        move = try fields.decodeIfPresent(Move.self, forKey: .move)
        sealedSync = try fields.decode(Bool.self, forKey: .sealedSync)
        try fields.require(.generation, (0...Int(FieldRules.maxWhole)).contains(generation))
        guard state == .ready else {
            for field in [CodingKeys.keyId, .wrappedKey, .keyUpdatedAt] {
                try fields.require(field, fields.decodeIfPresent(JSONValue.self, forKey: field) == nil)
            }
            key = nil
            return
        }
        try fields.require(.generation, generation > 0)
        key = Key(
            id: try fields.text(.keyId, where: SealedRules.isRev),
            wrapped: try fields.text(.wrappedKey) { (1...SealedRules.maxWrappedKeyBytes).contains($0.utf8.count) },
            updatedAt: try fields.text(.keyUpdatedAt, where: Self.isKeyTime)
        )
    }

    /// Only compared and sent back.
    static func isKeyTime(_ time: String) -> Bool { !time.isEmpty && SyncValidation.opaqueToken(time) != nil }
}

extension SealedVault.Move: Decodable {
    private enum CodingKeys: String, CodingKey { case device, startedAt, lastActivity, mine }

    init(from decoder: Decoder) throws {
        let fields = try decoder.container(keyedBy: CodingKeys.self)
        device = try fields.decodeIfPresent(String.self, forKey: .device).flatMap(SyncValidation.displayName)
        // Only shown, so any short text will do
        startedAt = try fields.text(.startedAt, where: SealedRules.isShortText)
        lastActivity = try fields.text(.lastActivity, where: SealedRules.isShortText)
        mine = try fields.decode(Bool.self, forKey: .mine)
    }
}

// MARK: - Items

extension SealedItem: Codable {
    private enum CodingKeys: String, CodingKey { case kind, id, noteId, rev, ancestors, blobs, gone, data }

    init(from decoder: Decoder) throws {
        let fields = try decoder.container(keyedBy: CodingKeys.self)
        kind = try fields.text(.kind, where: SealedRules.isKind)
        id = try fields.text(.id, where: SealedRules.isId)
        noteId = try fields.decodeIfPresent(String.self, forKey: .noteId)
        rev = try fields.text(.rev, where: SealedRules.isRev)
        ancestors = try fields.decode([String].self, forKey: .ancestors)
        blobs = try fields.decode([String].self, forKey: .blobs)
        gone = try fields.decode(Bool.self, forKey: .gone)
        let text = try fields.decode(String.self, forKey: .data)
        data = Data(base64Encoded: text) ?? Data()

        let isVersion = kind == BodyItem.Kind.version.rawValue
        try fields.require(.noteId, noteId.map(SealedRules.isId) ?? !isVersion)
        try fields.require(.gone, !(isVersion && gone))
        try fields.require(.ancestors, ancestors.allSatisfy(SealedRules.isRev) && Self.fits(ancestors))
        try fields.require(.blobs, blobs.allSatisfy(SealedRules.isId) && Self.fits(blobs))
        // Written back, as the decoder takes other spellings of the same bytes
        try fields.require(
            .data, data.count >= SealedRules.minSealedBytes && data.base64EncodedString().hasSameBytes(as: text)
        )
    }

    private static func fits(_ list: [String]) -> Bool {
        list.reduce(0) { $0 + $1.utf8.count } <= SealedRules.maxListBytes
    }

    func encode(to encoder: Encoder) throws {
        var fields = encoder.container(keyedBy: CodingKeys.self)
        try fields.encode(kind, forKey: .kind)
        try fields.encode(id, forKey: .id)
        try fields.encode(noteId, forKey: .noteId) // null, not left out
        try fields.encode(rev, forKey: .rev)
        try fields.encode(ancestors, forKey: .ancestors)
        try fields.encode(blobs, forKey: .blobs)
        try fields.encode(gone, forKey: .gone)
        try fields.encode(data.base64EncodedString(), forKey: .data)
    }
}

/// An item the server sent that the rest of its reply isn't lost for.
enum ReceivedItem: Sendable {
    case item(SealedItem)
    /// Not an item by the protocol's rules. What it's called, as far as that can be read.
    case unreadable(kind: String?, id: String?, rev: String?)
}

extension ReceivedItem: Decodable {
    private enum CodingKeys: String, CodingKey { case kind, id, rev }

    init(from decoder: Decoder) throws {
        if let item = try? SealedItem(from: decoder) {
            self = .item(item)
            return
        }
        let fields = try? decoder.container(keyedBy: CodingKeys.self)
        self = .unreadable(
            kind: try? fields?.text(.kind, where: SealedRules.isKind),
            id: try? fields?.text(.id, where: SealedRules.isId),
            rev: try? fields?.text(.rev, where: SealedRules.isRev)
        )
    }
}

/// One page of what has changed.
struct SealedPage: Sendable, Decodable {
    /// In the order the server stored them.
    let items: [ReceivedItem]
    /// Opaque. For the next page, or the next pull.
    let nextCursor: String
    let hasMore: Bool
    /// How many items come after this page.
    let remaining: Int
    let inboxCount: Int

    /// Whether this can be the answer to that request. More of the same page is no answer:
    /// asking for it would never end.
    func answers(cursor: String, limit: Int) -> Bool {
        items.count <= limit && remaining >= 0 && inboxCount >= 0
            && !nextCursor.isEmpty && SyncValidation.opaqueToken(nextCursor) != nil
            && !(hasMore && (items.isEmpty || nextCursor.hasSameBytes(as: cursor)))
    }
}

// MARK: - A push

/// What became of one item of a push.
struct PushResult: Sendable {
    enum Outcome: Sendable {
        /// The server has it. A version can be there under another `rev` than the one that
        /// was pushed: then it's another version, and this one isn't stored.
        case accepted(rev: String)
        /// The server's copy isn't among those it's built on. Without `copies`, push it again
        /// by itself: the reply had no room for them.
        case rejected(ServerCopies?)
        /// A version of a note that the server lacks or has as deleted. It isn't sent.
        case skipped
        /// Refused by itself, so it has to be held back.
        case refused(Refusal)
    }

    enum Refusal: String, Sendable {
        /// 413: over a limit of its own, or one of a proxy's.
        case tooLarge
        /// 400: it breaks a rule of the server's.
        case badRequest
    }

    let kind, id: String
    /// Of the state that was pushed.
    let token: String
    let rev: String
    let outcome: Outcome
}

/// What the server has instead of an item it rejected.
struct ServerCopies: Sendable {
    /// As with a pulled item, it may not be readable, or not open.
    let head: ReceivedItem
    /// The newest version that both sides are built on, if the server found one.
    let ancestor: SealedItem?
}

/// The answer to one request of a push.
struct PushAnswer: Sendable {
    let results: [PushResult]
    /// Files that the accepted items name and the server lacks.
    let missingBlobs: [String]
    /// False if there may be more missing than the reply could name.
    var namesAllMissingBlobs: Bool { missingBlobs.count < SealedRules.maxMissingBlobs }
}

struct PushReply: Decodable {
    struct Accepted: Decodable { let kind, id, rev: String }
    struct Skipped: Decodable { let kind, id: String }
    struct Rejected: Decodable {
        let kind, id: String
        let head: ReceivedItem?
        let ancestor: ReceivedItem?
    }

    let accepted: [Accepted]
    let rejected: [Rejected]
    let skipped: [Skipped]
    let missingBlobs: [String]

    /// Nil unless each of `items` is in exactly one list, where it can be, and nothing else is.
    func answer(to items: [OutgoingItem]) -> PushAnswer? {
        guard missingBlobs.count <= SealedRules.maxMissingBlobs, missingBlobs.allSatisfy(SealedRules.isId) else {
            return nil
        }
        var outcomes: [ItemKey: PushResult.Outcome] = [:]
        let pushed = Dictionary(items.map { (ItemKey(kind: $0.item.kind, id: $0.item.id), $0.item) }) { first, _ in first }

        /// False if the item wasn't pushed, has its answer, or can't have this one.
        func settle(_ kind: String, _ id: String, _ outcome: (_ isVersion: Bool, SealedItem) -> PushResult.Outcome?) -> Bool {
            let key = ItemKey(kind: kind, id: id)
            guard outcomes[key] == nil, let item = pushed[key],
                  let outcome = outcome(item.kind == BodyItem.Kind.version.rawValue, item) else { return false }
            outcomes[key] = outcome
            return true
        }

        let isValid = accepted.allSatisfy { entry in
            settle(entry.kind, entry.id) { isVersion, item in
                SealedRules.isRev(entry.rev) && (isVersion || entry.rev == item.rev) ? .accepted(rev: entry.rev) : nil
            }
        } && rejected.allSatisfy { entry in
            settle(entry.kind, entry.id) { isVersion, item in
                isVersion ? nil : .rejected(entry.copies(of: item))
            }
        } && skipped.allSatisfy { entry in
            settle(entry.kind, entry.id) { isVersion, _ in isVersion ? .skipped : nil }
        }
        guard isValid, outcomes.count == items.count else { return nil }

        return PushAnswer(
            results: items.compactMap { pushed in
                outcomes[ItemKey(kind: pushed.item.kind, id: pushed.item.id)].map {
                    PushResult(
                        kind: pushed.item.kind, id: pushed.item.id, token: pushed.token, rev: pushed.item.rev, outcome: $0
                    )
                }
            },
            missingBlobs: missingBlobs
        )
    }
}

extension PushReply.Rejected {
    fileprivate func copies(of item: SealedItem) -> ServerCopies? {
        guard let head else { return nil }
        guard case .item(let copy) = head, copy.kind == item.kind, copy.id.hasSameBytes(as: item.id) else {
            // Under the name it was asked by, whatever it calls itself
            return ServerCopies(head: .unreadable(kind: item.kind, id: item.id, rev: head.rev), ancestor: nil)
        }
        // One that can't be the ancestor is none, as if the server had found none
        guard case .item(let common) = ancestor, common.kind == BodyItem.Kind.version.rawValue,
              common.noteId?.hasSameBytes(as: item.id) == true else {
            return ServerCopies(head: head, ancestor: nil)
        }
        return ServerCopies(head: head, ancestor: common)
    }
}

extension ReceivedItem {
    fileprivate var rev: String? {
        switch self {
        case .item(let item): item.rev
        case .unreadable(_, _, let rev): rev
        }
    }
}

// MARK: - Checks

/// Whether a reply is small enough to parse. A few bytes can stand for a value that takes many
/// times that in memory, so 64 MiB of them could end the app.
enum ReplyShape {
    /// An item's lists in a page are three deep; the rest is for fields to come.
    static let maxDepth = 32
    /// More than a full page has, if all that its 16 MiB hold are ancestors.
    static let maxValues = 1_000_000

    /// Also false for anything but UTF-8 without a byte order mark. The decoder would take UTF-16
    /// and UTF-32 as well, in which the bytes counted here mean something else; JSON in those has
    /// zero bytes.
    static func isParsable(_ json: Data) -> Bool {
        json.withUnsafeBytes { (bytes: UnsafeRawBufferPointer) in
            guard !bytes.starts(with: [0xEF, 0xBB, 0xBF]) else { return false }
            let (quote, backslash) = (UInt8(ascii: "\""), UInt8(ascii: "\\"))
            var (depth, values, isInText) = (0, 1, false)
            var index = 0
            while index < bytes.count {
                let byte = bytes[index]
                guard byte != 0 else { return false }
                if byte >= 0x80 {
                    // Outside a text it's no JSON
                    guard isInText, let length = characterLength(bytes, at: index) else { return false }
                    index += length
                    continue
                }
                index += 1
                if isInText {
                    if byte == quote {
                        isInText = false
                    } else if byte == backslash, index < bytes.count, bytes[index] == quote || bytes[index] == backslash {
                        index += 1
                    }
                    continue
                }
                switch byte {
                case quote: isInText = true
                case UInt8(ascii: "["), UInt8(ascii: "{"): (depth, values) = (depth + 1, values + 1)
                case UInt8(ascii: "]"), UInt8(ascii: "}"): depth -= 1
                case UInt8(ascii: ","): values += 1
                default: break
                }
                if depth > maxDepth || values > maxValues { return false }
            }
            return true
        }
    }

    /// How many bytes the character at `index` takes, if it isn't ASCII, or nil if it's no
    /// UTF-8 (RFC 3629, section 4).
    private static func characterLength(_ bytes: UnsafeRawBufferPointer, at index: Int) -> Int? {
        let (length, second): (Int, ClosedRange<UInt8>)
        switch bytes[index] {
        case 0xC2...0xDF: (length, second) = (2, 0x80...0xBF)
        case 0xE0: (length, second) = (3, 0xA0...0xBF)
        case 0xED: (length, second) = (3, 0x80...0x9F)
        case 0xE1...0xEF: (length, second) = (3, 0x80...0xBF)
        case 0xF0: (length, second) = (4, 0x90...0xBF)
        case 0xF1...0xF3: (length, second) = (4, 0x80...0xBF)
        case 0xF4: (length, second) = (4, 0x80...0x8F)
        default: return nil
        }
        guard index + length <= bytes.count, second.contains(bytes[index + 1]) else { return nil }
        for next in index + 2..<index + length where !(0x80...0xBF).contains(bytes[next]) { return nil }
        return length
    }
}

extension KeyedDecodingContainer {
    /// Never says what the value was.
    func require(_ key: Key, _ isAllowed: Bool) throws {
        guard isAllowed else {
            throw DecodingError.dataCorruptedError(forKey: key, in: self, debugDescription: "Not allowed")
        }
    }

    func text(_ key: Key, where isAllowed: (String) -> Bool) throws -> String {
        let text = try decode(String.self, forKey: key)
        try require(key, isAllowed(text))
        return text
    }
}
