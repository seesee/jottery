import Foundation

// The JSON inside a sealed item: reading and writing the body of a note, a
// version, a search or a deletion. docs/sealed-body-fixture.json is the contract
// with the other clients: every field, its default, and what is refused.
//
// A refused body is never stored, so refusing locks the item out of sync. Only
// what would be unsafe or meaningless to store is refused. What only affects how
// a note looks, or where a search stands, is dropped instead.
//
// Fields this client doesn't know are kept in `extra` and written back, so that a
// later version can add one without losing it here.
//
// Nothing calls this until sealed sync is switched on
// (docs/superpowers/plans/2026-12-30-sealed-sync-0-roadmap.md).

/// Any JSON. Whole numbers of 64 bits are kept exactly, and all others as doubles.
enum JSONValue: Sendable, Equatable {
    case null
    case bool(Bool)
    case integer(Int64)
    case double(Double)
    case string(String)
    case array([JSONValue])
    case object([String: JSONValue])

    /// Null is as good as absent.
    fileprivate var ifPresent: JSONValue? { self == .null ? nil : self }

    fileprivate var string: String? {
        if case .string(let value) = self { value } else { nil }
    }

    fileprivate var bool: Bool? {
        if case .bool(let value) = self { value } else { nil }
    }

    fileprivate var integer: Int64? {
        if case .integer(let value) = self { value } else { nil }
    }

    fileprivate var array: [JSONValue]? {
        if case .array(let value) = self { value } else { nil }
    }

    fileprivate var strings: [String]? {
        guard let array else { return nil }
        let strings = array.compactMap(\.string)
        return strings.count == array.count ? strings : nil
    }
}

extension JSONValue: Codable {
    /// How deep the TUI's JSON reader goes, the body itself included.
    private static let maxDepth = 127

    init(from decoder: Decoder) throws {
        let container = try decoder.singleValueContainer()
        // Most values are text, so that is tried first
        if let value = try? container.decode(String.self) {
            self = .string(value)
        } else if container.decodeNil() {
            self = .null
        } else if let value = try? container.decode(Bool.self) {
            self = .bool(value)
        } else if let value = try? container.decode(Int64.self) {
            self = .integer(value) // 3.0 too
        } else if let value = try? container.decode(Double.self) {
            self = .double(value)
        } else {
            guard decoder.codingPath.count < Self.maxDepth else {
                throw DecodingError.dataCorruptedError(in: container, debugDescription: "Nested too deep")
            }
            if var list = try? decoder.unkeyedContainer() {
                var values: [JSONValue] = []
                while !list.isAtEnd { values.append(try list.decode(JSONValue.self)) }
                self = .array(values)
            } else {
                self = .object(try container.decode([String: JSONValue].self))
            }
        }
    }

    func encode(to encoder: Encoder) throws {
        var container = encoder.singleValueContainer()
        switch self {
        case .null: try container.encodeNil()
        case .bool(let value): try container.encode(value)
        case .integer(let value): try container.encode(value)
        case .double(let value): try container.encode(value)
        case .string(let value): try container.encode(value)
        case .array(let value): try container.encode(value)
        case .object(let value): try container.encode(value)
        }
    }
}

/// The item a body came from, by what the server calls it. The server also gives a
/// version's noteId, which is for its own use: clients go by the one in the body.
struct BodyItem: Sendable {
    enum Kind: String, Decodable, Sendable { case note, version, search }

    let kind: Kind
    let id, rev: String
}

/// Why a body isn't read or written. It never says what the value was, only the field.
enum BodyRefusal: Error, Equatable {
    /// Not a JSON object in UTF-8 that every client can hold.
    case unreadable
    /// Missing or not allowed.
    case field(String)
    /// The genuine body of another item.
    case wrongItem
    /// Not what the item's rev was made from.
    case wrongRevision
}

typealias BodyExtra = [String: JSONValue]

struct AttachmentBody: Sendable, Equatable {
    var id, filename, mimeType: String
    var size: Int
    var extra: BodyExtra
}

struct NoteBody: Sendable, Equatable {
    var id, createdAt, modifiedAt, content: String
    var tags: [String]
    var attachments: [AttachmentBody]
    var pinned: Bool
    var archived: Bool
    var archivedAt: String?
    var locked: Bool
    var lockedAt: String?
    var deleted: Bool
    var deletedAt: String?
    var version: Int
    var wordWrap: Bool?
    var syntaxLanguage, color: String?
    var contentHash: String
    var parentHash: String?
    var hashChain: [String]
    var extra: BodyExtra
}

struct VersionBody: Sendable, Equatable {
    var versionKey, noteId: String
    var version: Int
    var createdAt, syncedAt, content: String
    var tags: [String]
    var attachments: [AttachmentBody]
    var syntaxLanguage: String?
    var wordWrap: Bool?
    var color: String?
    var reason, contentHash: String
    var parentHash: String?
    var extra: BodyExtra
}

struct SearchBody: Sendable, Equatable {
    var id, name, query: String
    var order: Int
    var createdAt, modifiedAt: String
    var deleted: Bool
    var deletedAt: String?
    var version: Int
    var contentHash: String
    var hashChain: [String]
    var extra: BodyExtra
}

/// Of a note or a search that was deleted for good.
struct DeletionBody: Sendable, Equatable {
    var deletedAt, contentHash: String
    var hashChain: [String]
    var extra: BodyExtra
}

enum SealedBody: Sendable, Equatable {
    case note(NoteBody)
    case version(VersionBody)
    case search(SearchBody)
    case deletion(DeletionBody)
}

// MARK: - Types of field

enum FieldRules {
    /// The largest whole number the web client holds exactly.
    static let maxWhole: Int64 = (1 << 53) - 1
    /// The TUI holds a version in 32 bits.
    static let maxVersion = Int64(Int32.max)
    static let maxChainEntries = 1_000
    static let fallbackMimeType = "application/octet-stream"

    /// The names every JavaScript object has. The web client uses languages and
    /// colours as lookup keys, so it drops these, and all clients have to drop
    /// the same.
    private static let inheritedNames: Set<String> = [
        "constructor", "hasOwnProperty", "isPrototypeOf", "propertyIsEnumerable",
        "toLocaleString", "toString", "valueOf",
    ]

    private static func isLetterOrDigit(_ byte: UInt8) -> Bool {
        switch byte {
        case UInt8(ascii: "0")...UInt8(ascii: "9"), UInt8(ascii: "A")...UInt8(ascii: "Z"),
             UInt8(ascii: "a")...UInt8(ascii: "z"): true
        default: false
        }
    }

    /// Whether every byte is an ASCII letter, a digit or one of `others`. By
    /// bytes, as one `Character` can be a letter with an accent.
    private static func isMade(_ text: some Sequence<UInt8>, with others: String) -> Bool {
        text.allSatisfy { isLetterOrDigit($0) || others.utf8.contains($0) }
    }

    static func isUUID(_ text: String) -> Bool {
        let bytes = Array(text.utf8)
        return bytes.count == 36 && bytes.enumerated().allSatisfy { index, byte in
            switch index {
            case 8, 13, 18, 23: byte == UInt8(ascii: "-")
            default: isLetterOrDigit(byte) && (byte | 0x20 < UInt8(ascii: "g"))
            }
        }
    }

    static func isToken(_ text: String) -> Bool {
        (16...128).contains(text.utf8.count) && isMade(text.utf8, with: "+/=_-")
    }

    static func isName(_ text: String) -> Bool {
        (1...64).contains(text.utf8.count) && text.utf8.first.map(isLetterOrDigit) == true
            && isMade(text.utf8, with: "+#._-") && !inheritedNames.contains(text)
    }

    static func isMimeType(_ text: String) -> Bool {
        guard text.utf8.count <= 255 else { return false }
        let halves = text.utf8.split(separator: UInt8(ascii: ";"), maxSplits: 1, omittingEmptySubsequences: false)
        let parts = halves[0].split(separator: UInt8(ascii: "/"), omittingEmptySubsequences: false)
        return parts.count == 2
            && parts.allSatisfy { $0.first.map(isLetterOrDigit) == true && isMade($0, with: "!#$&^_.+-") }
            && (halves.count == 1 || isMade(halves[1], with: "!#$&^_.+ =\",;/:-"))
    }

    /// The date is kept as written. `Date(iso8601:)` alone would take 30 February
    /// and 24 o'clock.
    static func isDate(_ text: String) -> Bool {
        let bytes = Array(text.utf8)
        func number(_ range: Range<Int>) -> Int? {
            guard range.upperBound <= bytes.count else { return nil }
            return bytes[range].reduce(0 as Int?) { sum, byte in
                guard let sum, (UInt8(ascii: "0")...UInt8(ascii: "9")).contains(byte) else { return nil }
                return sum * 10 + Int(byte - UInt8(ascii: "0"))
            }
        }
        func has(_ character: Unicode.Scalar, at index: Int) -> Bool {
            index < bytes.count && bytes[index] == UInt8(ascii: character)
        }

        guard let year = number(0..<4), has("-", at: 4), let month = number(5..<7), has("-", at: 7),
              let day = number(8..<10), has("T", at: 10), let hour = number(11..<13), has(":", at: 13),
              let minute = number(14..<16), has(":", at: 16), let second = number(17..<19),
              (1...12).contains(month), (1...days(in: month, of: year)).contains(day),
              hour < 24, minute < 60, second < 60
        else { return false }

        var end = 19
        if has(".", at: end) {
            let decimals = bytes[(end + 1)...].prefix { (UInt8(ascii: "0")...UInt8(ascii: "9")).contains($0) }.count
            guard (1...9).contains(decimals) else { return false }
            end += 1 + decimals
        }

        var offset = 0
        if has("Z", at: end) {
            end += 1
        } else {
            guard has("+", at: end) || has("-", at: end), let hours = number(end + 1..<end + 3), has(":", at: end + 3),
                  let minutes = number(end + 4..<end + 6), hours < 24, minutes < 60
            else { return false }
            offset = (hours * 60 + minutes) * (has("-", at: end) ? -1 : 1)
            end += 6
        }
        guard end == bytes.count else { return false }

        // The TUI writes a date in UTC, where the year still has to be 1 to 9999
        let minuteInUTC = hour * 60 + minute - offset
        if year == 0 { return month == 12 && day == 31 && minuteInUTC >= 24 * 60 }
        if year == 1 && month == 1 && day == 1 { return minuteInUTC >= 0 }
        if year == 9999 && month == 12 && day == 31 { return minuteInUTC < 24 * 60 }
        return true
    }

    /// The same instant as a body may have it, or nil if `text` is no date. An import and a
    /// restored backup store what the file said. Text that will do is kept as it is, and any
    /// other is written as `canonicalDate` does.
    static func date(from text: String) -> String? {
        isDate(text) ? text : canonicalDate(from: text)
    }

    /// `YYYY-MM-DDTHH:MM:SS.mmmZ`, cut to milliseconds and not rounded: the one spelling that
    /// every client makes of an instant. Nil if `text` is no date.
    static func canonicalDate(from text: String) -> String? {
        guard let date = isDate(text) ? text : tidied(text) else { return nil }
        let bytes = Array(date.utf8)
        func number(_ range: Range<Int>) -> Int { Int(String(decoding: bytes[range], as: UTF8.self)) ?? 0 }
        let decimals = bytes[19] == UInt8(ascii: ".") ? bytes[20...].prefix { $0 >= UInt8(ascii: "0") && $0 <= UInt8(ascii: "9") } : []
        let milliseconds = String(decoding: decimals.prefix(3), as: UTF8.self)
            .padding(toLength: 3, withPad: "0", startingAt: 0)

        var (year, month, day) = (number(0..<4), number(5..<7), number(8..<10))
        var minute = number(11..<13) * 60 + number(14..<16)
        if bytes.last != UInt8(ascii: "Z") {
            let end = bytes.count
            let offset = number(end - 5..<end - 3) * 60 + number(end - 2..<end)
            minute += bytes[end - 6] == UInt8(ascii: "-") ? offset : -offset
        }
        // At most a day either way
        if minute < 0 {
            (minute, day) = (minute + 24 * 60, day - 1)
            if day == 0 {
                (year, month) = month == 1 ? (year - 1, 12) : (year, month - 1)
                day = days(in: month, of: year)
            }
        } else if minute >= 24 * 60 {
            (minute, day) = (minute - 24 * 60, day + 1)
            if day > days(in: month, of: year) {
                (year, month, day) = month == 12 ? (year + 1, 1, 1) : (year, month + 1, 1)
            }
        }
        return String(
            format: "%04d-%02d-%02dT%02d:%02d:%02d.", year, month, day, minute / 60, minute % 60, number(17..<19)
        ) + milliseconds + "Z"
    }

    /// Another spelling of a date, such as a space for the `T`, as RFC 3339 has it. What has no
    /// timezone is taken to be in UTC.
    private static func tidied(_ text: String) -> String? {
        let parts = #/\s*([0-9]{4}-[0-9]{2}-[0-9]{2})(?:[Tt\ ]([0-9]{2}:[0-9]{2})(:[0-9]{2})?(?:[.,]([0-9]*))?\s*([Zz]|[+\-][0-9]{2}(?::?[0-9]{2})?)?)?\s*/#
        guard let (_, day, time, seconds, decimals, zone) = text.wholeMatch(of: parts)?.output else { return nil }
        var made = "\(day)T\(time ?? "00:00")\(seconds ?? ":00")"
        if let decimals, !decimals.isEmpty { made += ".\(decimals.prefix(9))" }
        let offset = (zone ?? "Z").uppercased().filter { $0 != ":" }
        made += offset == "Z" ? offset : "\(offset.prefix(3)):\(offset.count > 3 ? offset.suffix(2) : "00")"
        return isDate(made) ? made : nil
    }

    private static func days(in month: Int, of year: Int) -> Int {
        switch month {
        case 4, 6, 9, 11: 30
        case 2: year % 4 == 0 && (year % 100 != 0 || year % 400 == 0) ? 29 : 28
        default: 31
        }
    }
}

// MARK: - Reading

/// A JSON object whose fields are taken out by name. What is left is what this
/// client doesn't know.
private struct Fields {
    private(set) var rest: BodyExtra

    init(_ object: BodyExtra) { rest = object }

    mutating func optional<Value>(_ name: String, _ read: (JSONValue) -> Value?) throws -> Value? {
        guard let value = rest.removeValue(forKey: name)?.ifPresent else { return nil }
        guard let result = read(value) else { throw BodyRefusal.field(name) }
        return result
    }

    mutating func required<Value>(_ name: String, _ read: (JSONValue) -> Value?) throws -> Value {
        guard let value = try optional(name, read) else { throw BodyRefusal.field(name) }
        return value
    }

    mutating func text(_ name: String) throws -> String {
        try required(name, \.string)
    }

    mutating func text(_ name: String, where isAllowed: (String) -> Bool) throws -> String {
        try required(name) { $0.string.flatMap { isAllowed($0) ? $0 : nil } }
    }

    /// Text that is dropped, not refused, if it isn't what it should be.
    mutating func text(_ name: String, ifFit fits: (String) -> Bool) throws -> String? {
        try optional(name, \.string).flatMap { fits($0) ? $0 : nil }
    }

    mutating func date(_ name: String) throws -> String {
        try text(name, where: FieldRules.isDate)
    }

    mutating func optionalDate(_ name: String) throws -> String? {
        try optional(name) { $0.string.flatMap { FieldRules.isDate($0) ? $0 : nil } }
    }

    mutating func flag(_ name: String) throws -> Bool? {
        try optional(name, \.bool)
    }

    mutating func whole(_ name: String, in range: ClosedRange<Int64>) throws -> Int? {
        try optional(name) { $0.integer.flatMap { range.contains($0) ? Int($0) : nil } }
    }

    /// Where a search stands. A number that is no place is dropped, not refused.
    mutating func place(_ name: String) throws -> Int? {
        let places = -FieldRules.maxWhole...FieldRules.maxWhole
        return try optional(name) { value -> Int?? in
            switch value {
            case .integer(let place): .some(places.contains(place) ? Int(place) : nil)
            case .double: .some(nil)
            default: nil
            }
        } ?? nil
    }

    mutating func version() throws -> Int {
        guard let version = try whole("version", in: 0...FieldRules.maxVersion) else { throw BodyRefusal.field("version") }
        return version
    }

    mutating func tags() throws -> [String] {
        try required("tags", \.strings)
    }

    mutating func token() throws -> String {
        try text("contentHash", where: FieldRules.isToken)
    }

    /// The chain, which starts with `token`, without the entries that are no tokens.
    mutating func chain(startingWith token: String) throws -> [String] {
        try required("hashChain") { value in
            guard let chain = value.strings, chain.count <= FieldRules.maxChainEntries, chain.first == token
            else { return nil }
            return chain.filter(FieldRules.isToken)
        }
    }

    mutating func attachments() throws -> [AttachmentBody] {
        try required("attachments") { value in
            guard let entries = value.array else { return nil }
            let read = entries.compactMap { try? AttachmentBody($0) }
            return read.count == entries.count ? read : nil
        }
    }
}

// Each reads its fields in the fixture's order: the first bad one is named

extension AttachmentBody {
    fileprivate init(_ value: JSONValue) throws {
        guard case .object(let object) = value else { throw BodyRefusal.field("attachments") }
        var fields = Fields(object)
        id = try fields.text("id", where: FieldRules.isUUID)
        filename = try fields.text("filename")
        mimeType = try fields.text("mimeType", ifFit: FieldRules.isMimeType) ?? FieldRules.fallbackMimeType
        guard let size = try fields.whole("size", in: 0...FieldRules.maxWhole) else { throw BodyRefusal.field("size") }
        self.size = size
        extra = fields.rest
    }
}

extension NoteBody {
    fileprivate init(_ fields: inout Fields) throws {
        id = try fields.text("id", where: FieldRules.isUUID)
        createdAt = try fields.date("createdAt")
        modifiedAt = try fields.date("modifiedAt")
        content = try fields.text("content")
        tags = try fields.tags()
        attachments = try fields.attachments()
        pinned = try fields.flag("pinned") ?? false
        archived = try fields.flag("archived") ?? false
        archivedAt = try fields.optionalDate("archivedAt")
        locked = try fields.flag("locked") ?? false
        lockedAt = try fields.optionalDate("lockedAt")
        deleted = try fields.flag("deleted") ?? false
        deletedAt = try fields.optionalDate("deletedAt")
        version = try fields.version()
        wordWrap = try fields.flag("wordWrap")
        syntaxLanguage = try fields.text("syntaxLanguage", ifFit: FieldRules.isName)
        color = try fields.text("color", ifFit: FieldRules.isName)
        contentHash = try fields.token()
        parentHash = try fields.text("parentHash", ifFit: FieldRules.isToken)
        hashChain = try fields.chain(startingWith: contentHash)
        extra = fields.rest
    }
}

extension VersionBody {
    fileprivate init(_ fields: inout Fields) throws {
        versionKey = try fields.text("versionKey")
        noteId = try fields.text("noteId", where: FieldRules.isUUID)
        version = try fields.version()
        createdAt = try fields.date("createdAt")
        syncedAt = try fields.optionalDate("syncedAt") ?? createdAt
        content = try fields.text("content")
        tags = try fields.tags()
        attachments = try fields.attachments()
        syntaxLanguage = try fields.text("syntaxLanguage", ifFit: FieldRules.isName)
        wordWrap = try fields.flag("wordWrap")
        color = try fields.text("color", ifFit: FieldRules.isName)
        reason = try fields.text("reason", ifFit: FieldRules.isName) ?? "sync"
        contentHash = try fields.token()
        parentHash = try fields.text("parentHash", ifFit: FieldRules.isToken)
        extra = fields.rest
        // Its note's id and a colon, for one from before UUIDs
        guard FieldRules.isUUID(versionKey) || versionKey.utf8.starts(with: "\(noteId):".utf8)
        else { throw BodyRefusal.field("versionKey") }
    }
}

extension SearchBody {
    fileprivate init(_ fields: inout Fields) throws {
        id = try fields.text("id", where: FieldRules.isUUID)
        name = try fields.text("name")
        query = try fields.text("query")
        order = try fields.place("order") ?? 0
        createdAt = try fields.date("createdAt")
        modifiedAt = try fields.date("modifiedAt")
        deleted = try fields.flag("deleted") ?? false
        deletedAt = try fields.optionalDate("deletedAt")
        version = try fields.version()
        contentHash = try fields.token()
        hashChain = try fields.chain(startingWith: contentHash)
        extra = fields.rest
    }
}

extension DeletionBody {
    fileprivate init(_ fields: inout Fields) throws {
        _ = try fields.required("gone") { $0 == .bool(true) ? true : nil }
        deletedAt = try fields.date("deletedAt")
        contentHash = try fields.token()
        hashChain = try fields.chain(startingWith: contentHash)
        extra = fields.rest
    }
}

extension SealedBody {
    /// Read an opened item. Every error is a `BodyRefusal`.
    static func read(_ item: BodyItem, _ bytes: Data, keys: SyncKeys) throws -> SealedBody {
        let body = try decode(item.kind, bytes)
        let isItsOwn: Bool
        let rev: String?
        switch body {
        case .note(let note):
            isItsOwn = note.id.hasSameBytes(as: item.id)
            rev = try? keys.revisionId(.note, id: note.id, token: note.contentHash)
        case .version(let version):
            isItsOwn = version.versionKey.hasSameBytes(as: item.id)
            // That of the state it holds
            rev = try? keys.revisionId(.note, id: version.noteId, token: version.contentHash)
        case .search(let search):
            isItsOwn = search.id.hasSameBytes(as: item.id)
            rev = try? keys.revisionId(.search, id: search.id, token: search.contentHash)
        case .deletion(let deletion):
            // It has no id: the rev is made from the item's
            isItsOwn = FieldRules.isUUID(item.id)
            rev = try? keys.revisionId(item.kind == .search ? .search : .note, id: item.id, token: deletion.contentHash)
        }
        guard isItsOwn else { throw BodyRefusal.wrongItem }
        guard rev == item.rev else { throw BodyRefusal.wrongRevision }
        return body
    }

    /// The body, by itself: whether it is that of the item it came from is for
    /// `read` to say.
    private static func decode(_ kind: BodyItem.Kind, _ bytes: Data) throws -> SealedBody {
        let object = try parse(bytes)
        let isGone = object["gone"] != nil
        var fields = Fields(object)
        switch kind {
        case .version:
            // A version goes with its note
            guard !isGone else { throw BodyRefusal.field("gone") }
            return .version(try VersionBody(&fields))
        case .note where isGone, .search where isGone: return .deletion(try DeletionBody(&fields))
        case .note: return .note(try NoteBody(&fields))
        case .search: return .search(try SearchBody(&fields))
        }
    }

    private static func parse(_ bytes: Data) throws -> BodyExtra {
        // JSONDecoder also takes UTF-16, which has zero bytes, and a byte order
        // mark. JSON in UTF-8 has neither
        guard !bytes.contains(0), !bytes.starts(with: [0xEF, 0xBB, 0xBF]),
              case .object(let object)? = try? JSONDecoder().decode(JSONValue.self, from: bytes)
        else { throw BodyRefusal.unreadable }
        return object
    }
}

// MARK: - Writing

/// The known fields over the unknown ones. One that is absent is left out, even
/// if an unknown one has its name.
private func written(over extra: BodyExtra, _ known: [String: JSONValue?]) -> BodyExtra {
    var fields = extra
    for (name, value) in known { fields[name] = value }
    return fields
}

private func json(_ text: String?) -> JSONValue? { text.map(JSONValue.string) }
private func json(_ flag: Bool?) -> JSONValue? { flag.map(JSONValue.bool) }
private func json(_ number: Int) -> JSONValue { .integer(Int64(number)) }
private func json(_ texts: [String]) -> JSONValue { .array(texts.map(JSONValue.string)) }

private func json(_ attachments: [AttachmentBody]) -> JSONValue {
    .array(attachments.map { attachment in
        .object(written(over: attachment.extra, [
            "id": json(attachment.id),
            "filename": json(attachment.filename),
            "mimeType": json(attachment.mimeType),
            "size": json(attachment.size),
        ]))
    })
}

extension SealedBody {
    /// Write a body for sealing. Throws a `BodyRefusal` for one that no client would
    /// read: sent, it would lock its item out of sync on every other device. What
    /// reading only drops is no error.
    func write() throws -> Data {
        let encoder = JSONEncoder()
        encoder.outputFormatting = [.sortedKeys, .withoutEscapingSlashes]
        // A number that JSON can't hold. The encoder's own error has it in it
        guard let bytes = try? encoder.encode(JSONValue.object(fields)) else { throw BodyRefusal.unreadable }
        // With the reader itself, so that the two can't come to differ
        _ = try Self.decode(kind, bytes)
        return bytes
    }

    private var kind: BodyItem.Kind {
        switch self {
        case .note, .deletion: .note
        case .version: .version
        case .search: .search
        }
    }

    private var fields: BodyExtra {
        switch self {
        case .note(let note): Self.live(written(over: note.extra, [
            "id": json(note.id),
            "createdAt": json(note.createdAt),
            "modifiedAt": json(note.modifiedAt),
            "content": json(note.content),
            "tags": json(note.tags),
            "attachments": json(note.attachments),
            "pinned": json(note.pinned),
            "archived": json(note.archived),
            "archivedAt": json(note.archivedAt),
            "locked": json(note.locked),
            "lockedAt": json(note.lockedAt),
            "deleted": json(note.deleted),
            "deletedAt": json(note.deletedAt),
            "version": json(note.version),
            "wordWrap": json(note.wordWrap),
            "syntaxLanguage": json(note.syntaxLanguage),
            "color": json(note.color),
            "contentHash": json(note.contentHash),
            "parentHash": json(note.parentHash),
            "hashChain": json(note.hashChain),
        ]))
        case .version(let version): Self.live(written(over: version.extra, [
            "versionKey": json(version.versionKey),
            "noteId": json(version.noteId),
            "version": json(version.version),
            "createdAt": json(version.createdAt),
            "syncedAt": json(version.syncedAt),
            "content": json(version.content),
            "tags": json(version.tags),
            "attachments": json(version.attachments),
            "syntaxLanguage": json(version.syntaxLanguage),
            "wordWrap": json(version.wordWrap),
            "color": json(version.color),
            "reason": json(version.reason),
            "contentHash": json(version.contentHash),
            "parentHash": json(version.parentHash),
        ]))
        case .search(let search): Self.live(written(over: search.extra, [
            "id": json(search.id),
            "name": json(search.name),
            "query": json(search.query),
            "order": json(search.order),
            "createdAt": json(search.createdAt),
            "modifiedAt": json(search.modifiedAt),
            "deleted": json(search.deleted),
            "deletedAt": json(search.deletedAt),
            "version": json(search.version),
            "contentHash": json(search.contentHash),
            "hashChain": json(search.hashChain),
        ]))
        case .deletion(let deletion): written(over: deletion.extra, [
            "gone": .bool(true),
            "deletedAt": json(deletion.deletedAt),
            "contentHash": json(deletion.contentHash),
            "hashChain": json(deletion.hashChain),
        ])
        }
    }

    /// Without an unknown field that would make a deletion of it.
    private static func live(_ fields: BodyExtra) -> BodyExtra {
        fields.filter { $0.key != "gone" }
    }
}
