import CryptoKit
import Foundation
import Testing

@testable import Jottery

/// docs/sealed-item-fixture.json, which every client runs: what one seals the
/// others must open, and what one refuses the others must refuse.
enum SealedItemFixture {
    struct File: Decodable {
        let syncKey, sealKey, revKey, keyId: String
        let items: [Item]
        let blobs: [Blob]
        let revs: [Rev]
        let legacyTokens: [LegacyToken]
        let wrapped, wrappedRefused: [Wrapped]
        let refused: [Refused]
    }

    struct Item: Decodable, Sendable, CustomTestStringConvertible {
        let name, kind, id, token, rev, nonce, body, sealed: String
        var testDescription: String { name }
        var itemName: ItemName { ItemName(kind: kind, id: id, rev: rev) }
    }

    struct Blob: Decodable, Sendable, CustomTestStringConvertible {
        let name, id, nonce, bytes, sealed: String
        var testDescription: String { name }
    }

    struct Rev: Decodable, Sendable, CustomTestStringConvertible {
        let name, kind, id, token, rev: String
        var testDescription: String { name }
    }

    struct LegacyToken: Decodable, Sendable, CustomTestStringConvertible {
        let name, kind, id, date, token: String
        var testDescription: String { name }
    }

    struct Wrapped: Decodable, Sendable, CustomTestStringConvertible {
        let name, password, userId, blob: String
        let generation: Int
        var testDescription: String { name }

        func unwrap() throws -> Data {
            try WrappedSyncKey.unwrap(blob, password: password, userId: userId, generation: generation)
        }
    }

    struct Refused: Decodable, Sendable, CustomTestStringConvertible {
        let name, kind, id, rev, sealed: String
        var testDescription: String { name }
    }

    static let file: File? = {
        // Up from this file to the repository root, which the simulator can read.
        let root = URL(fileURLWithPath: #filePath)
            .deletingLastPathComponent().deletingLastPathComponent()
            .deletingLastPathComponent().deletingLastPathComponent()
        let url = root.appendingPathComponent("docs/sealed-item-fixture.json")
        return (try? Data(contentsOf: url)).flatMap { try? JSONDecoder().decode(File.self, from: $0) }
    }()

    static func bytes(_ base64: String) -> Data {
        Data(base64Encoded: base64)!
    }

    static func keys() throws -> SyncKeys {
        try SyncKeys(syncKey: bytes(#require(file).syncKey))
    }
}

/// The same bytes as a slice of something longer, so that its indices don't start at 0.
private func slice(_ data: Data) -> Data {
    let padded = Data(repeating: 0xEE, count: 7) + data + Data(repeating: 0xEE, count: 3)
    return padded[7..<(7 + data.count)]
}

private let name = ItemName(kind: "note", id: "an-id", rev: "a-rev")

private func nonce(_ base64: String) throws -> AES.GCM.Nonce {
    try AES.GCM.Nonce(data: SealedItemFixture.bytes(base64))
}

private func raw(_ key: SymmetricKey) -> Data {
    key.withUnsafeBytes { Data($0) }
}

struct SealedItemFixtureTests {

    typealias Fixture = SealedItemFixture

    /// Guards the parameterised tests below, which would pass with no cases.
    @Test func theFixtureIsLoaded() throws {
        let file = try #require(Fixture.file)
        #expect(!file.items.isEmpty)
        #expect(!file.blobs.isEmpty)
        #expect(!file.revs.isEmpty)
        #expect(!file.legacyTokens.isEmpty)
        #expect(!file.wrapped.isEmpty)
        #expect(!file.refused.isEmpty)
        #expect(!file.wrappedRefused.isEmpty)
    }

    // MARK: - Keys

    @Test func derivesTheFixtureKeys() throws {
        let file = try #require(Fixture.file)
        let keys = try Fixture.keys()
        #expect(raw(keys.sealKey) == Fixture.bytes(file.sealKey))
        #expect(raw(keys.revKey) == Fixture.bytes(file.revKey))
        #expect(keys.keyId == file.keyId)
    }

    @Test func derivesTheSameKeysFromASliceOfData() throws {
        let file = try #require(Fixture.file)
        let keys = try SyncKeys(syncKey: slice(Fixture.bytes(file.syncKey)))
        #expect(keys.keyId == file.keyId)
    }

    @Test(arguments: [0, 16, 31, 33])
    func takesOnlyA32ByteSyncKey(_ length: Int) {
        #expect(throws: SealedDataError.unsupportedKey) {
            try SyncKeys(syncKey: Data(repeating: 1, count: length))
        }
    }

    // MARK: - Items and files

    @Test(arguments: Fixture.file?.items ?? [])
    func sealsAndOpensAnItem(_ item: Fixture.Item) throws {
        let keys = try Fixture.keys()
        let sealed = try keys.sealItem(item.itemName, body: item.body, nonceForTesting: nonce(item.nonce))
        #expect(sealed == Fixture.bytes(item.sealed))
        // The bytes, as `==` on two strings calls different spellings of é equal
        #expect(Array(try keys.openItem(item.itemName, sealed).utf8) == Array(item.body.utf8))
    }

    @Test(arguments: Fixture.file?.items ?? [])
    func opensAnItemThatIsASliceOfData(_ item: Fixture.Item) throws {
        let body = try Fixture.keys().openItem(item.itemName, slice(Fixture.bytes(item.sealed)))
        #expect(Array(body.utf8) == Array(item.body.utf8))
    }

    @Test(arguments: Fixture.file?.blobs ?? [])
    func sealsAndOpensAFile(_ blob: Fixture.Blob) throws {
        let keys = try Fixture.keys()
        let bytes = Fixture.bytes(blob.bytes)
        let sealed = try keys.sealBlob(id: blob.id, slice(bytes), nonceForTesting: nonce(blob.nonce))
        #expect(sealed == Fixture.bytes(blob.sealed))
        #expect(try keys.openBlob(id: blob.id, sealed) == bytes)
        #expect(try keys.openBlob(id: blob.id, slice(sealed)) == bytes)
    }

    @Test func roundTripsTenMegabytes() throws {
        let keys = try Fixture.keys()
        let bytes = Data((0..<(10 * 1024 * 1024)).map { UInt8(truncatingIfNeeded: $0) })
        let sealed = try keys.sealBlob(id: "an-id", bytes)
        #expect(sealed.count == bytes.count + 29)
        #expect(try keys.openBlob(id: "an-id", sealed) == bytes)
    }

    @Test func usesANewNonceEachTime() throws {
        let keys = try Fixture.keys()
        #expect(try keys.sealItem(name, body: "x") != keys.sealItem(name, body: "x"))
        #expect(try keys.sealBlob(id: "an-id", Data([1])) != keys.sealBlob(id: "an-id", Data([1])))
    }

    @Test(arguments: Fixture.file?.refused ?? [])
    func refusesWhatItMustNotOpen(_ refused: Fixture.Refused) throws {
        let keys = try Fixture.keys()
        let sealed = Fixture.bytes(refused.sealed)
        for data in [sealed, slice(sealed)] {
            #expect(throws: SealedDataError.unreadable) {
                if refused.kind == "blob" {
                    _ = try keys.openBlob(id: refused.id, data)
                } else {
                    _ = try keys.openItem(ItemName(kind: refused.kind, id: refused.id, rev: refused.rev), data)
                }
            }
        }
    }

    @Test func refusesEveryTruncationOfAnEnvelope() throws {
        let keys = try Fixture.keys()
        let sealed = try keys.sealItem(name, body: "text")
        for length in 0..<sealed.count {
            #expect(throws: SealedDataError.unreadable) { try keys.openItem(name, sealed.prefix(length)) }
        }
    }

    @Test func keepsAByteOrderMark() throws {
        let keys = try Fixture.keys()
        let sealed = try keys.sealItem(name, body: "\u{FEFF}text")
        let body = try keys.openItem(name, sealed)
        #expect(Array(body.utf8) == [0xEF, 0xBB, 0xBF] + Array("text".utf8))
    }

    @Test(arguments: [[0xFF, 0xFE], [0x61, 0xC3], [0xED, 0xA0, 0x80], [0xC0, 0xAF]] as [[UInt8]])
    func refusesABodyThatIsNotUTF8(_ bytes: [UInt8]) throws {
        let keys = try Fixture.keys()
        // Sealed properly under the item's name, so that only the text can refuse it
        let aad = Data("jottery/2\nnote\nan-id\na-rev".utf8)
        let box = try AES.GCM.seal(Data(bytes), using: keys.sealKey, authenticating: aad)
        let sealed = try Data([0x02]) + #require(box.combined)
        #expect(throws: SealedDataError.unreadable) { try keys.openItem(name, sealed) }
    }

    /// "\r\n" is one Character to Swift, so a search of the String for "\n" misses it.
    @Test(arguments: ["a\nb", "a\r\nb", "\n"])
    func refusesALineFeedInAName(_ bad: String) throws {
        let keys = try Fixture.keys()
        let sealed = try keys.sealItem(name, body: "x")
        let wrapped = try #require(Fixture.file?.wrapped.first)
        let calls: [() throws -> Void] = [
            { _ = try keys.sealItem(ItemName(kind: bad, id: "i", rev: "r"), body: "x") },
            { _ = try keys.sealItem(ItemName(kind: "note", id: bad, rev: "r"), body: "x") },
            { _ = try keys.sealItem(ItemName(kind: "note", id: "i", rev: bad), body: "x") },
            { _ = try keys.openItem(ItemName(kind: bad, id: "an-id", rev: "a-rev"), sealed) },
            { _ = try keys.openItem(ItemName(kind: "note", id: bad, rev: "a-rev"), sealed) },
            { _ = try keys.openItem(ItemName(kind: "note", id: "an-id", rev: bad), sealed) },
            { _ = try keys.sealBlob(id: bad, Data([1])) },
            { _ = try keys.openBlob(id: bad, sealed) },
            { _ = try keys.revisionId(.note, id: bad, token: "t") },
            { _ = try keys.revisionId(.note, id: "i", token: bad) },
            { _ = try keys.legacyToken(kind: bad, id: "i", date: "d") },
            { _ = try keys.legacyToken(kind: "note", id: bad, date: "d") },
            { _ = try keys.legacyToken(kind: "note", id: "i", date: bad) },
            { _ = try WrappedSyncKey.wrap(WrappedSyncKey.generate(), password: "p", userId: bad, generation: 1) },
            { _ = try WrappedSyncKey.unwrap(wrapped.blob, password: "p", userId: bad, generation: 1) },
        ]
        for call in calls {
            #expect(throws: SealedDataError.invalidName) { try call() }
        }
    }

    @Test func namesThatAreSpeltDifferentlyAreDifferent() throws {
        let composed = ItemName(kind: "note", id: "\u{E9}", rev: "r")
        let decomposed = ItemName(kind: "note", id: "e\u{301}", rev: "r")
        #expect(composed != decomposed)
        let keys = try Fixture.keys()
        let sealed = try keys.sealItem(composed, body: "x")
        #expect(throws: SealedDataError.unreadable) { try keys.openItem(decomposed, sealed) }
    }

    // MARK: - Revision ids and tokens

    @Test(arguments: Fixture.file?.revs ?? [])
    func makesARevisionId(_ rev: Fixture.Rev) throws {
        let kind = try #require(RevisionKind(rawValue: rev.kind))
        #expect(try Fixture.keys().revisionId(kind, id: rev.id, token: rev.token) == rev.rev)
    }

    @Test(arguments: Fixture.file?.items ?? [])
    func givesAnItemTheRevOfItsToken(_ item: Fixture.Item) throws {
        // A version's rev is that of the note state it holds, not of its own name
        var kind = RevisionKind.note
        var id = item.id
        if item.kind == "version" {
            struct Body: Decodable { let noteId: String }
            id = try JSONDecoder().decode(Body.self, from: Data(item.body.utf8)).noteId
        } else {
            kind = try #require(RevisionKind(rawValue: item.kind))
        }
        #expect(try Fixture.keys().revisionId(kind, id: id, token: item.token) == item.rev)
    }

    @Test(arguments: Fixture.file?.legacyTokens ?? [])
    func makesALegacyToken(_ legacy: Fixture.LegacyToken) throws {
        let token = try Fixture.keys().legacyToken(kind: legacy.kind, id: legacy.id, date: legacy.date)
        #expect(token == legacy.token)
    }

    @Test func makesANewTokenOfSixteenBytes() throws {
        let token = SyncKeys.newToken()
        #expect(token != SyncKeys.newToken())
        #expect(token.count == 22)
        #expect(!token.contains { "+/=".contains($0) })
    }

    // MARK: - Wrapped keys

    @Test(arguments: Fixture.file?.wrapped ?? [])
    func unwrapsAWrappedKey(_ wrapped: Fixture.Wrapped) throws {
        let file = try #require(Fixture.file)
        #expect(try wrapped.unwrap() == Fixture.bytes(file.syncKey))
    }

    /// Without this the decomposed case would pass for the wrong reason if the
    /// fixture, or its reading, ever normalised the two passwords.
    @Test func theTwoAccentedPasswordsAreDifferentBytes() throws {
        let file = try #require(Fixture.file)
        let composed = try #require(file.wrapped.first { $0.name == "accents and an emoji, not normalised" })
        let decomposed = try #require(file.wrappedRefused.first { $0.name == "the same password, decomposed" })
        #expect(composed.password == decomposed.password)
        #expect(Array(composed.password.utf8) != Array(decomposed.password.utf8))
    }

    @Test(arguments: Fixture.file?.wrappedRefused ?? [])
    func refusesAWrappedKey(_ wrapped: Fixture.Wrapped) {
        let expected: SealedDataError = Self.wrongPasswordCases.contains(wrapped.name) ? .wrongPassword : .unsupportedKey
        #expect(throws: expected) { try wrapped.unwrap() }
    }

    private struct Derived: Error {}

    /// Everything but a wrong password, name or generation is told from the blob alone.
    @Test(arguments: Fixture.file?.wrappedRefused ?? [])
    func refusesAnUnsupportedBlobWithoutDeriving(_ wrapped: Fixture.Wrapped) {
        var derived = false
        #expect(throws: (any Error).self) {
            try WrappedSyncKey.unwrap(wrapped.blob, userId: wrapped.userId, generation: wrapped.generation) { _, _ in
                derived = true
                throw Derived()
            }
        }
        #expect(derived == Self.wrongPasswordCases.contains(wrapped.name))
    }

    // AES-GCM can't tell a wrong password from a key wrapped for someone or something else
    private static let wrongPasswordCases = [
        "wrong password",
        "the same password, decomposed",
        "another user id",
        "generation 2 for a key wrapped at 1",
    ]

    /// The password is passed with its length, so a NUL doesn't end it.
    @Test func aPasswordHoldingANulWrapsAndUnwraps() throws {
        let key = WrappedSyncKey.generate()
        let blob = try WrappedSyncKey.wrap(key, password: "a\0b", userId: "user", generation: 1)
        #expect(try WrappedSyncKey.unwrap(blob, password: "a\0b", userId: "user", generation: 1) == key)
        #expect(throws: SealedDataError.wrongPassword) {
            try WrappedSyncKey.unwrap(blob, password: "a", userId: "user", generation: 1)
        }
    }

    /// Unwraps the first fixture blob, altered, and counts the derivations it starts.
    private func derivations(
        replacing part: String, with other: String, expecting error: SealedDataError
    ) throws -> [UInt32] {
        let wrapped = try #require(Fixture.file?.wrapped.first)
        let blob = wrapped.blob.replacingOccurrences(of: part, with: other)
        #expect(wrapped.blob.contains(part))
        var counts: [UInt32] = []
        #expect(throws: error) {
            try WrappedSyncKey.unwrap(blob, userId: wrapped.userId, generation: 1) { _, iterations in
                counts.append(iterations)
                throw Derived()
            }
        }
        return counts
    }

    @Test(arguments: [
        "0", "-1", "1.5", "99999", "100000.5", "10000001", "4000000000", "1e400", "-1e400", "1e300",
        "\"100000\"", "true", "null", "NaN", "Infinity", "[100000]",
    ])
    func refusesABadIterationCountWithoutDeriving(_ count: String) throws {
        let counts = try derivations(
            replacing: "\"iterations\":100000", with: "\"iterations\":\(count)", expecting: .unsupportedKey)
        #expect(counts.isEmpty)
    }

    @Test(arguments: [100_000, 10_000_000] as [UInt32])
    func takesTheLowestAndHighestIterationCounts(_ count: UInt32) throws {
        // The derivation here fails, so only the count that reached it matters
        let counts = try derivations(
            replacing: "\"iterations\":100000", with: "\"iterations\":\(count)", expecting: .unsupportedKey)
        #expect(counts == [count])
    }

    @Test(arguments: [
        ("\"v\":2", "\"v\":true"),
        ("Wlo=\"", "Wlo==\""),
        ("Wlo=\"", "Wlo= \""),
        ("\"iv\":\"", "\"iv\":\" "),
        ("\"iv\":\"p6enp6enp6enp6en\"", "\"iv\":\"p6enp6enp6en\""),
        ("\"ciphertext\":\"gKsi", "\"ciphertext\":\"gK_i"),
    ])
    func refusesAnAlteredBlobWithoutDeriving(_ part: String, _ other: String) throws {
        let counts = try derivations(replacing: part, with: other, expecting: .unsupportedKey)
        #expect(counts.isEmpty)
    }

    /// An empty salt or a ciphertext shorter than its tag is well formed, so it
    /// is refused by the decryption, as in the TUI.
    @Test(arguments: [
        ("WlpaWlpaWlpaWlpaWlpaWlpaWlpaWlpaWlpaWlpaWlo=", ""),
        ("gKsiIBoNOI1kXfUefo0ls9WjpL5Fhyzk6+OtoiatcbgMAzPunXOqxAGuovxF7Yf+", ""),
        ("gKsiIBoNOI1kXfUefo0ls9WjpL5Fhyzk6+OtoiatcbgMAzPunXOqxAGuovxF7Yf+", "AAAA"),
    ])
    func refusesAnEmptyOrShortField(_ part: String, _ other: String) throws {
        let wrapped = try #require(Fixture.file?.wrapped.first)
        let blob = wrapped.blob.replacingOccurrences(of: part, with: other)
        #expect(blob != wrapped.blob)
        #expect(throws: SealedDataError.wrongPassword) {
            try WrappedSyncKey.unwrap(
                blob, password: wrapped.password, userId: wrapped.userId, generation: 1)
        }
    }

    @Test(arguments: [31, 33])
    func refusesAWrappedKeyThatIsNot32Bytes(_ length: Int) throws {
        let key = SymmetricKey(size: .bits256)
        // Sealed properly, so that only the length can refuse it
        let aad = Data("jottery/2/key\nuser\n1".utf8)
        let box = try AES.GCM.seal(Data(repeating: 1, count: length), using: key, authenticating: aad)
        let iv = Data(box.nonce).base64EncodedString()
        let ciphertext = (box.ciphertext + box.tag).base64EncodedString()
        let blob = """
            {"v":2,"kdf":"pbkdf2-sha256","iterations":100000,"salt":"","iv":"\(iv)","ciphertext":"\(ciphertext)"}
            """
        #expect(throws: SealedDataError.unsupportedKey) {
            try WrappedSyncKey.unwrap(blob, userId: "user", generation: 1) { _, _ in key }
        }
    }

    @Test(arguments: [-1, Int.min, 1 << 53, Int.max])
    func takesNoGenerationTheWebClientCantHold(_ generation: Int) throws {
        let wrapped = try #require(Fixture.file?.wrapped.first)
        #expect(throws: SealedDataError.invalidName) {
            try WrappedSyncKey.wrap(WrappedSyncKey.generate(), password: "p", userId: "user", generation: generation)
        }
        #expect(throws: SealedDataError.invalidName) {
            try WrappedSyncKey.unwrap(wrapped.blob, userId: "user", generation: generation) { _, _ in
                Issue.record("derived")
                throw Derived()
            }
        }
    }

    @Test(arguments: [0, (1 << 53) - 1])
    func wrapsAtTheLimitsOfAGeneration(_ generation: Int) throws {
        let key = WrappedSyncKey.generate()
        let blob = try WrappedSyncKey.wrap(key, password: "p", userId: "user", generation: generation)
        #expect(try WrappedSyncKey.unwrap(blob, password: "p", userId: "user", generation: generation) == key)
    }

    @Test func wrapsSoThatItCanBeUnwrappedWithANewSaltEachTime() throws {
        struct Blob: Decodable {
            let v, iterations: Int
            let kdf, salt, iv, ciphertext: String
        }
        let key = WrappedSyncKey.generate()
        #expect(key.count == 32)
        #expect(key != WrappedSyncKey.generate())

        let blobs = try (0..<2).map { _ in
            try WrappedSyncKey.wrap(slice(key), password: "password", userId: "user", generation: 3)
        }
        let parsed = try blobs.map { try JSONDecoder().decode(Blob.self, from: Data($0.utf8)) }

        // The one accepted text
        let oneText = #/\{"v":2,"kdf":"pbkdf2-sha256","iterations":1000000,"salt":"[A-Za-z0-9+\/]{43}=",/#
        let rest = #/"iv":"[A-Za-z0-9+\/]{16}","ciphertext":"[A-Za-z0-9+\/]{64}"\}/#
        for blob in blobs {
            let head = try #require(blob.prefixMatch(of: oneText))
            #expect(try rest.wholeMatch(in: blob[head.range.upperBound...]) != nil)
        }
        #expect(parsed[0].v == 2)
        #expect(parsed[0].kdf == "pbkdf2-sha256")
        #expect(parsed[0].iterations == 1_000_000)
        #expect(Data(base64Encoded: parsed[0].salt)?.count == 32)
        #expect(parsed[0].salt != parsed[1].salt)
        #expect(parsed[0].iv != parsed[1].iv)
        for blob in blobs {
            #expect(try WrappedSyncKey.unwrap(blob, password: "password", userId: "user", generation: 3) == key)
        }
    }

    @Test(arguments: [0, 31, 33])
    func wrapsOnlyA32ByteKey(_ length: Int) {
        #expect(throws: SealedDataError.unsupportedKey) {
            try WrappedSyncKey.wrap(Data(repeating: 1, count: length), password: "p", userId: "u", generation: 1)
        }
    }
}
