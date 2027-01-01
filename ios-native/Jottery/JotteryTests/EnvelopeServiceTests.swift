import CryptoKit
import Foundation
import os
import Testing

@testable import Jottery

/// In-memory stand-in for the sync server's wrapped-key endpoint.
final class FakeKeyServerProtocol: URLProtocol, @unchecked Sendable {

    nonisolated(unsafe) static var storedBlob: String? {
        didSet { revision += 1 }
    }
    nonisolated(unsafe) static var revision = 0
    nonisolated(unsafe) static var putCount = 0
    /// What each PUT brought, taken or not.
    nonisolated(unsafe) static var putBlobs: [String] = []
    /// False for an older server: no `updatedAt`, and any PUT overwrites.
    nonisolated(unsafe) static var supportsConditionalWrites = true
    /// What the last PUT asked for.
    nonisolated(unsafe) static var lastReplace: Bool?
    nonisolated(unsafe) static var lastIfMatch: String?
    /// Runs as the next PUT arrives: another device getting in first.
    nonisolated(unsafe) static var beforeNextPut: (() -> Void)?
    /// Runs as the next GET arrives.
    nonisolated(unsafe) static var beforeNextGet: (() -> Void)?
    nonisolated(unsafe) static var failPuts = false
    nonisolated(unsafe) static var failGets = false
    /// First uploads to refuse although nothing's stored: a key that appeared
    /// as this device wrote, and has gone again by the next read.
    nonisolated(unsafe) static var firstUploadsToLose = 0
    /// Sent as `updatedAt` in place of the real revision.
    nonisolated(unsafe) static var plantedUpdatedAt: String?
    /// DELETE requests seen: revoking the calling device (`sync/device`).
    nonisolated(unsafe) static var deleteCount = 0

    static func reset(blob: String? = nil) {
        storedBlob = blob
        putCount = 0
        putBlobs = []
        supportsConditionalWrites = true
        lastReplace = nil
        lastIfMatch = nil
        beforeNextPut = nil
        beforeNextGet = nil
        failPuts = false
        failGets = false
        firstUploadsToLose = 0
        plantedUpdatedAt = nil
        deleteCount = 0
    }

    override class func canInit(with request: URLRequest) -> Bool { true }
    override class func canonicalRequest(for request: URLRequest) -> URLRequest { request }

    override func startLoading() {
        let status: Int
        var body = Data()

        switch request.httpMethod {
        case "GET":
            Self.beforeNextGet?()
            Self.beforeNextGet = nil
            if Self.failGets {
                status = 503
                body = Data("unavailable".utf8)
            } else if let blob = Self.storedBlob {
                status = 200
                body = (try? JSONEncoder().encode(WrappedKeyResponse(
                    blob: blob, kdfVersion: 1, kdfIterations: 1_000_000,
                    updatedAt: Self.plantedUpdatedAt ?? (Self.supportsConditionalWrites ? "revision-\(Self.revision)" : nil)
                ))) ?? Data()
            } else {
                status = 404
                body = Data("No wrapped key found".utf8)
            }
        case "PUT":
            Self.putCount += 1
            Self.beforeNextPut?()
            Self.beforeNextPut = nil
            let ifMatch = request.value(forHTTPHeaderField: "If-Match")
            Self.lastIfMatch = ifMatch
            if Self.failPuts {
                status = 500
                body = Data("boom".utf8)
            } else if let put = try? JSONDecoder().decode(PutWrappedKeyRequest.self, from: Self.readBody(request)) {
                Self.lastReplace = put.replace
                Self.putBlobs.append(put.blob)
                let refused = Self.supportsConditionalWrites && (ifMatch.map {
                    $0 != "revision-\(Self.revision)" || Self.storedBlob == nil
                } ?? (put.replace == false && Self.storedBlob != nil))
                let lost = put.replace == false && Self.firstUploadsToLose > 0
                if lost { Self.firstUploadsToLose -= 1 }
                if refused || lost {
                    status = 409
                } else {
                    Self.storedBlob = put.blob
                    status = 200
                }
            } else {
                status = 400
            }
        case "DELETE":
            Self.deleteCount += 1
            status = 200
        default:
            status = 405
        }

        let response = HTTPURLResponse(
            url: request.url!, statusCode: status, httpVersion: "HTTP/1.1", headerFields: nil
        )!
        client?.urlProtocol(self, didReceive: response, cacheStoragePolicy: .notAllowed)
        client?.urlProtocol(self, didLoad: body)
        client?.urlProtocolDidFinishLoading(self)
    }

    override func stopLoading() {}

    static func readBody(_ request: URLRequest) -> Data {
        if let body = request.httpBody { return body }
        guard let stream = request.httpBodyStream else { return Data() }
        stream.open()
        defer { stream.close() }
        var data = Data()
        var buffer = [UInt8](repeating: 0, count: 4096)
        while stream.hasBytesAvailable {
            let count = stream.read(&buffer, maxLength: buffer.count)
            if count <= 0 { break }
            data.append(buffer, count: count)
        }
        return data
    }
}

/// Keeps the wrapped keys that it's sent, but the first only once the test says so: a request can be
/// overtaken on its way.
private final class SlowKeyServerProtocol: URLProtocol, @unchecked Sendable {
    private struct State {
        var kept: [String] = []
        var land: (@Sendable () -> Void)?
        var hasHeld = false
    }
    private static let state = OSAllocatedUnfairLock(initialState: State())

    static var kept: [String] { state.withLock { $0.kept } }
    static var isHolding: Bool { state.withLock { $0.land != nil } }
    static func reset() { state.withLock { $0 = State() } }
    static func letFirstLand() { state.withLock { $0.land.take() }?() }

    override class func canInit(with request: URLRequest) -> Bool { true }
    override class func canonicalRequest(for request: URLRequest) -> URLRequest { request }

    override func startLoading() {
        let blob = (try? JSONDecoder().decode(PutWrappedKeyRequest.self, from: FakeKeyServerProtocol.readBody(request)))?.blob
        let land: @Sendable () -> Void = { [self] in
            Self.state.withLock { $0.kept.append(blob ?? "") }
            client?.urlProtocol(self, didReceive: HTTPURLResponse(
                url: request.url!, statusCode: 200, httpVersion: "HTTP/1.1", headerFields: nil
            )!, cacheStoragePolicy: .notAllowed)
            client?.urlProtocolDidFinishLoading(self)
        }
        let isFirst = Self.state.withLock { state in
            defer { state.hasHeld = true }
            if !state.hasHeld { state.land = land }
            return !state.hasHeld
        }
        if !isFirst { land() }
    }

    override func stopLoading() {}
}

/// The server holds a copy of the master key wrapped with a key derived from a
/// password and the user ID. It must be wrapped with the notes password, which
/// never leaves the device, and never with the server password, which the
/// server sees in plaintext at login. A key the server password opens proves
/// nothing, because the server could have wrapped it, so it is never adopted.
/// Blobs older builds wrote that way are repaired by a device that has synced.
@Suite(.serialized)
@MainActor
struct EnvelopeServiceTests {

    private let userId = MadeUp.userId
    private let notesPassword = MadeUp.password
    private let serverPassword = MadeUp.accountPassword

    private func makeState() throws -> AppState {
        let dir = FileManager.default.temporaryDirectory
            .appendingPathComponent("jottery-envelope-tests-\(UUID().uuidString)", isDirectory: true)
        try FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
        let state = AppState()
        try state.initialise(database: TestFolder.database(in: dir))
        return state
    }

    private func makeClient() -> SyncClient {
        let configuration = URLSessionConfiguration.ephemeral
        configuration.protocolClasses = [FakeKeyServerProtocol.self]
        return SyncClient(
            endpoint: MadeUp.server, apiKey: "device-key", configuration: configuration
        )
    }

    private func wrap(_ masterKey: Data, with password: String) throws -> String {
        let wrappingKey = try CryptoService.deriveWrappingKey(password: password, userId: userId)
        return try CryptoService.serializeEncryptedJSON(
            CryptoService.wrapMasterKey(masterKey, with: wrappingKey)
        )
    }

    private func unwrap(_ blob: String, with password: String) -> Data? {
        guard let wrappingKey = try? CryptoService.deriveWrappingKey(password: password, userId: userId),
              let encrypted = try? CryptoService.parseEncryptedJSON(blob) else { return nil }
        return try? CryptoService.unwrapMasterKey(encrypted, with: wrappingKey)
    }

    // MARK: - First device publishes the key

    private func reconcile(
        masterKey: Data,
        hasSynced: Bool,
        hasOpened: Bool = false
    ) async throws -> EnvelopeService.WrappedKeyOutcome {
        try await EnvelopeService.reconcileWrappedKey(
            syncClient: makeClient(),
            userId: userId,
            password: notesPassword,
            masterKeyData: masterKey,
            hasSyncedWithAccount: hasSynced,
            hasOpenedServerKey: hasOpened
        ).outcome
    }

    @Test func publishUploadsTheKeyWrappedWithTheNotesPassword() async throws {
        FakeKeyServerProtocol.reset()
        let masterKey = CryptoService.generateMasterKey()

        let outcome = try await reconcile(masterKey: masterKey, hasSynced: false)

        #expect(outcome == .published)
        let blob = try #require(FakeKeyServerProtocol.storedBlob)
        #expect(unwrap(blob, with: notesPassword) == masterKey)
        #expect(unwrap(blob, with: serverPassword) == nil)
    }

    @Test func aKeyTheNotesPasswordOpensIsNeverOverwrittenEvenIfItDiffers() async throws {
        let existing = try wrap(CryptoService.generateMasterKey(), with: notesPassword)
        FakeKeyServerProtocol.reset(blob: existing)

        // A different key under the same password means this device has
        // diverged, and replacing the account's key would damage the account.
        let outcome = try await reconcile(masterKey: CryptoService.generateMasterKey(), hasSynced: true)

        #expect(outcome == .leftAlone)
        #expect(FakeKeyServerProtocol.putCount == 0)
        #expect(FakeKeyServerProtocol.storedBlob == existing)
    }

    @Test func aDeviceThatHasSyncedRepairsAKeyTheNotesPasswordCantOpen() async throws {
        FakeKeyServerProtocol.reset(blob: try wrap(CryptoService.generateMasterKey(), with: serverPassword))
        let masterKey = CryptoService.generateMasterKey()

        let outcome = try await reconcile(masterKey: masterKey, hasSynced: true)

        #expect(outcome == .repaired)
        let blob = try #require(FakeKeyServerProtocol.storedBlob)
        #expect(unwrap(blob, with: notesPassword) == masterKey)
        #expect(unwrap(blob, with: serverPassword) == nil)
    }

    @Test func aDeviceThatHasNeverSyncedLeavesAKeyItCantOpen() async throws {
        let existing = try wrap(CryptoService.generateMasterKey(), with: serverPassword)
        FakeKeyServerProtocol.reset(blob: existing)

        // It can't know that it holds the account's key.
        let outcome = try await reconcile(masterKey: CryptoService.generateMasterKey(), hasSynced: false)

        #expect(outcome == .unreadable)
        #expect(FakeKeyServerProtocol.putCount == 0)
        #expect(FakeKeyServerProtocol.storedBlob == existing)
    }

    /// Without this, a device on the old password overwrites the blob after a
    /// password change elsewhere, and the two take turns to undo each other.
    @Test func aDeviceThatHasOpenedTheKeyNeverOverwritesOneItCantOpen() async throws {
        let existing = try wrap(CryptoService.generateMasterKey(), with: "changed-on-another-device")
        FakeKeyServerProtocol.reset(blob: existing)

        let outcome = try await reconcile(
            masterKey: CryptoService.generateMasterKey(), hasSynced: true, hasOpened: true
        )

        #expect(outcome == .passwordChangedElsewhere)
        #expect(FakeKeyServerProtocol.putCount == 0)
        #expect(FakeKeyServerProtocol.storedBlob == existing)
    }

    @Test func aMalformedServerBlobCountsAsUnreadable() async throws {
        FakeKeyServerProtocol.reset(blob: "not a wrapped key")
        let masterKey = CryptoService.generateMasterKey()

        #expect(try await reconcile(masterKey: masterKey, hasSynced: false) == .unreadable)
        #expect(try await reconcile(masterKey: masterKey, hasSynced: true) == .repaired)
    }

    @Test func publishReportsAnUploadFailure() async throws {
        FakeKeyServerProtocol.reset()
        FakeKeyServerProtocol.failPuts = true

        await #expect(throws: (any Error).self) {
            _ = try await reconcile(masterKey: CryptoService.generateMasterKey(), hasSynced: false)
        }
    }

    @Test func aFailedCheckNeverOverwritesTheServerKey() async throws {
        let existing = try wrap(CryptoService.generateMasterKey(), with: serverPassword)
        FakeKeyServerProtocol.reset(blob: existing)
        FakeKeyServerProtocol.failGets = true

        await #expect(throws: (any Error).self) {
            _ = try await reconcile(masterKey: CryptoService.generateMasterKey(), hasSynced: true)
        }
        #expect(FakeKeyServerProtocol.putCount == 0)
    }

    /// What a change of the password does for the account, on its own.
    private func sendKey(_ masterKey: Data, of state: AppState, under password: String) async throws -> Bool {
        let (sync, vault) = (try #require(state.syncRepo), try #require(state.encryptionRepo))
        let waiting = try #require(
            try await EnvelopeService.waitingKey(syncRepo: sync, newPassword: password, masterKeyData: masterKey)
        )
        try EnvelopeService.changePasswordLocal(
            encryptionRepo: vault, newPassword: password, masterKeyData: masterKey, sending: waiting
        )
        return await EnvelopeService.sendWaitingKey(syncRepo: sync, syncClient: makeClient(), over: waiting.connection)
    }

    private func runEnvelopeSetup(on state: AppState, password: String) async throws -> Bool {
        await EnvelopeService.tryEnvelopeSetup(
            appState: state, password: password, masterKey: try #require(state.keyManager.masterKey)
        )
    }

    /// Two devices, one account. Device A changes the notes password, then
    /// device B unlocks with the old one. B has opened the blob before, so it
    /// knows this isn't an old-format blob, and must leave A's change alone.
    @Test func aPasswordChangeOnOneDeviceSurvivesTheOtherUnlockingWithTheOldPassword() async throws {
        let deviceA = try await makeSyncedState()
        let deviceB = try await makeSyncedState()
        let masterKey = try #require(TestVaults.keyData(deviceA))
        deviceB.keyManager.unlockWithKeyData(masterKey)
        FakeKeyServerProtocol.reset(blob: try wrap(masterKey, with: notesPassword))
        for device in [deviceA, deviceB] {
            try #require(device.syncRepo).updateLastSync(at: Date().iso8601)
            #expect(try await runEnvelopeSetup(on: device, password: notesPassword))
            #expect(try device.syncRepo?.getMetadata()?.serverKeyOpened == true)
        }

        let newPassword = MadeUp.nextPassword
        #expect(try await sendKey(masterKey, of: deviceA, under: newPassword))
        let changed = try #require(FakeKeyServerProtocol.storedBlob)
        let putsAfterChange = FakeKeyServerProtocol.putCount

        #expect(try await runEnvelopeSetup(on: deviceB, password: notesPassword))

        #expect(FakeKeyServerProtocol.putCount == putsAfterChange)
        #expect(FakeKeyServerProtocol.storedBlob == changed)
        #expect(unwrap(changed, with: newPassword) == masterKey)
        #expect(deviceB.accountKeyNotice == .passwordChangedElsewhere)

        // Device A is unaffected, and neither device has been told anything wrong.
        #expect(try await runEnvelopeSetup(on: deviceA, password: newPassword))
        #expect(deviceA.accountKeyNotice == nil)
        #expect(FakeKeyServerProtocol.storedBlob == changed)
    }

    @Test func aDeviceHealsAnOldBlobOnlyOnce() async throws {
        FakeKeyServerProtocol.reset(blob: try wrap(CryptoService.generateMasterKey(), with: serverPassword))
        let state = try await makeSyncedState()
        try #require(state.syncRepo).updateLastSync(at: Date().iso8601)

        #expect(try await runEnvelopeSetup(on: state, password: notesPassword))
        #expect(FakeKeyServerProtocol.putCount == 1)
        #expect(try state.syncRepo?.getMetadata()?.serverKeyOpened == true)

        // Another device now changes the password, and this one must leave it.
        let later = try wrap(try #require(TestVaults.keyData(state)), with: "changed-on-another-device")
        FakeKeyServerProtocol.storedBlob = later
        #expect(try await runEnvelopeSetup(on: state, password: notesPassword))

        #expect(FakeKeyServerProtocol.putCount == 1)
        #expect(FakeKeyServerProtocol.storedBlob == later)
        #expect(state.accountKeyNotice == .passwordChangedElsewhere)
    }

    /// An upgrade goes by that while a change of the password can't reach the server.
    @Test("Another device's change of the password is told from the text that this device knew", arguments: [true, false])
    func theAccountsKeyIsKnownAgain(isLegacy: Bool) async throws {
        let state = try await isLegacy ? makeSyncedLegacyVault() : makeSyncedState()
        let (sync, key) = (try #require(state.syncRepo), try #require(TestVaults.keyData(state)))
        func owes() throws -> Bool {
            let blob = try #require(FakeKeyServerProtocol.storedBlob)
            try sync.savePendingWrappedKey("waiting")
            defer { try? sync.savePendingWrappedKey(nil) }
            return try sync.db.dbPool.read { try SyncRepository.owesOldKey(over: blob, in: $0) }
        }
        FakeKeyServerProtocol.reset(blob: try wrap(CryptoService.generateMasterKey(), with: serverPassword))
        try sync.updateLastSync(at: "2026-12-31T10:00:00Z")
        #expect(try await runEnvelopeSetup(on: state, password: notesPassword)) // repaired
        #expect(try FakeKeyServerProtocol.putCount == 1 && owes())
        FakeKeyServerProtocol.storedBlob = try wrap(key, with: notesPassword)
        #expect(try !owes())
        #expect(try await runEnvelopeSetup(on: state, password: notesPassword)) // opened
        #expect(try owes())
        #expect(try await sendKey(key, of: state, under: nextPassword)) // sent
        #expect(try owes())
        FakeKeyServerProtocol.storedBlob = try wrap(key, with: "changed-on-another-device")
        #expect(try await runEnvelopeSetup(on: state, password: nextPassword))
        #expect(try !owes())
        try sync.beginAccount(userId: userId)
        #expect(try owes(), "of another account nothing is known")
    }

    /// The flag belongs to one account: another account's blob is a new blob.
    @Test func connectingAnotherAccountStartsWithNothingKnownAboutItsKey() async throws {
        let state = try await makeSyncedState()
        let syncRepo = try #require(state.syncRepo)
        try syncRepo.updateLastSync(at: Date().iso8601)
        try syncRepo.markServerKeyOpened()
        try syncRepo.savePendingWrappedKey("blob")

        try syncRepo.beginAccount(userId: UUID().uuidString)

        let meta = try #require(try syncRepo.getMetadata())
        #expect(meta.serverKeyOpened == false)
        #expect(meta.lastSyncAt == nil)
        #expect(meta.pendingWrappedKey == nil)
    }

    // MARK: - Saying what an upload is for

    /// Two devices could both read "no key", and the second would overwrite the
    /// first. An upload says it expects to be the first, and the server refuses
    /// it if it isn't.
    @Test func aFirstUploadAsksNotToReplaceAnything() async throws {
        FakeKeyServerProtocol.reset()

        _ = try await reconcile(masterKey: CryptoService.generateMasterKey(), hasSynced: false)

        #expect(FakeKeyServerProtocol.lastReplace == false)
        #expect(FakeKeyServerProtocol.lastIfMatch == nil)
    }

    @Test func aRepairNamesTheBlobItRead() async throws {
        FakeKeyServerProtocol.reset(blob: try wrap(CryptoService.generateMasterKey(), with: serverPassword))
        let readRevision = "revision-\(FakeKeyServerProtocol.revision)"

        let outcome = try await reconcile(masterKey: CryptoService.generateMasterKey(), hasSynced: true)

        #expect(outcome == .repaired)
        #expect(FakeKeyServerProtocol.lastIfMatch == readRevision)
        #expect(FakeKeyServerProtocol.lastReplace == nil)
    }

    @Test func aPasswordChangeSaysToReplace() async throws {
        let state = try await makeSyncedState()
        let masterKey = try #require(TestVaults.keyData(state))
        FakeKeyServerProtocol.reset(blob: try wrap(masterKey, with: notesPassword))

        #expect(try await sendKey(masterKey, of: state, under: nextPassword))

        #expect(FakeKeyServerProtocol.lastReplace == true)
    }

    @Test func aFirstUploadThatLosesTheRaceLeavesTheWinnersKey() async throws {
        FakeKeyServerProtocol.reset()
        let theirs = try wrap(CryptoService.generateMasterKey(), with: notesPassword)
        FakeKeyServerProtocol.beforeNextPut = { FakeKeyServerProtocol.storedBlob = theirs }

        let outcome = try await reconcile(masterKey: CryptoService.generateMasterKey(), hasSynced: false)

        #expect(outcome == .leftAlone)
        #expect(FakeKeyServerProtocol.storedBlob == theirs)
        #expect(FakeKeyServerProtocol.putCount == 1)
    }

    /// The race D1 is about: this device reads an old blob, another changes the
    /// password, and this device's repair must not undo that. The blob that
    /// arrives still won't open here, which is exactly what makes it tempting.
    @Test func aRepairThatLosesTheRaceLeavesWhatTheOtherDeviceWrote() async throws {
        FakeKeyServerProtocol.reset(blob: try wrap(CryptoService.generateMasterKey(), with: serverPassword))
        let theirs = try wrap(CryptoService.generateMasterKey(), with: "changed-on-another-device")
        FakeKeyServerProtocol.beforeNextPut = { FakeKeyServerProtocol.storedBlob = theirs }

        let outcome = try await reconcile(masterKey: CryptoService.generateMasterKey(), hasSynced: true)

        #expect(outcome == .passwordChangedElsewhere)
        #expect(FakeKeyServerProtocol.storedBlob == theirs)
        #expect(FakeKeyServerProtocol.putCount == 1)  // read again, and didn't try again
    }

    @Test func aDeviceThatLostARepairNeverTriesAgain() async throws {
        FakeKeyServerProtocol.reset(blob: try wrap(CryptoService.generateMasterKey(), with: serverPassword))
        let state = try await makeSyncedState()
        try #require(state.syncRepo).updateLastSync(at: Date().iso8601)
        let theirs = try wrap(CryptoService.generateMasterKey(), with: "changed-on-another-device")
        FakeKeyServerProtocol.beforeNextPut = { FakeKeyServerProtocol.storedBlob = theirs }

        #expect(try await runEnvelopeSetup(on: state, password: notesPassword))
        #expect(state.accountKeyNotice == .passwordChangedElsewhere)
        #expect(FakeKeyServerProtocol.putCount == 1)

        #expect(try await runEnvelopeSetup(on: state, password: notesPassword))

        #expect(FakeKeyServerProtocol.putCount == 1)
        #expect(FakeKeyServerProtocol.storedBlob == theirs)
    }

    /// The refusal is the proof, so it must survive the read after it failing.
    /// Otherwise the next unlock sees an old-looking blob, with nothing saying
    /// otherwise, and repairs over the password change that caused the refusal.
    @Test func aRefusedRepairIsProofEvenIfReadingItAgainFails() async throws {
        FakeKeyServerProtocol.reset(blob: try wrap(CryptoService.generateMasterKey(), with: serverPassword))
        let state = try await makeSyncedState()
        try #require(state.syncRepo).updateLastSync(at: Date().iso8601)
        let theirs = try wrap(CryptoService.generateMasterKey(), with: "changed-on-another-device")
        FakeKeyServerProtocol.beforeNextPut = {
            FakeKeyServerProtocol.storedBlob = theirs
            FakeKeyServerProtocol.failGets = true
        }

        _ = try await runEnvelopeSetup(on: state, password: notesPassword)
        #expect(FakeKeyServerProtocol.putCount == 1)

        FakeKeyServerProtocol.failGets = false
        _ = try await runEnvelopeSetup(on: state, password: notesPassword)

        #expect(FakeKeyServerProtocol.putCount == 1, "repaired over another device's password change")
        #expect(FakeKeyServerProtocol.storedBlob == theirs)
    }

    @Test func aKeyThatKeepsChangingIsLeftAloneByAFirstUpload() async throws {
        FakeKeyServerProtocol.reset()
        let theirs = try wrap(CryptoService.generateMasterKey(), with: "changed-on-another-device")
        FakeKeyServerProtocol.beforeNextPut = {
            // Appears as this device writes, and has gone again by the next read.
            FakeKeyServerProtocol.storedBlob = theirs
            FakeKeyServerProtocol.failGets = true
        }

        let outcome = try await reconcile(masterKey: CryptoService.generateMasterKey(), hasSynced: true)

        #expect(outcome == .changedUnderThisDevice)
        #expect(FakeKeyServerProtocol.putCount == 1)
    }

    /// Two tries is as far as it goes. This unlock leaves it, and the next one looks again.
    @Test func aKeyThatBeatsBothFirstUploadsIsLeftForTheNextUnlock() async throws {
        FakeKeyServerProtocol.reset()
        FakeKeyServerProtocol.firstUploadsToLose = 2

        let outcome = try await reconcile(masterKey: CryptoService.generateMasterKey(), hasSynced: true)

        #expect(outcome == .changedUnderThisDevice)
        #expect(FakeKeyServerProtocol.putCount == 2)
        #expect(FakeKeyServerProtocol.storedBlob == nil)
    }

    @Test func aLegacyVaultThatLosesARepairNeverTriesAgain() async throws {
        FakeKeyServerProtocol.reset(blob: try wrap(CryptoService.generateMasterKey(), with: serverPassword))
        let state = try await makeSyncedLegacyVault()
        try #require(state.syncRepo).updateLastSync(at: Date().iso8601)
        let theirs = try wrap(CryptoService.generateMasterKey(), with: "changed-on-another-device")
        FakeKeyServerProtocol.beforeNextPut = { FakeKeyServerProtocol.storedBlob = theirs }

        #expect(try await !runEnvelopeSetup(on: state, password: notesPassword))
        #expect(state.accountKeyNotice == .passwordChangedElsewhere)
        #expect(try state.encryptionRepo?.get()?.envelopeVersion == nil)  // nothing changed here

        state.accountKeyNotice = nil
        #expect(try await runEnvelopeSetup(on: state, password: notesPassword))

        #expect(FakeKeyServerProtocol.putCount == 1)
        #expect(FakeKeyServerProtocol.storedBlob == theirs)
        #expect(state.accountKeyNotice == .passwordChangedElsewhere)
    }

    @Test func anOlderServerStillGetsRepaired() async throws {
        FakeKeyServerProtocol.reset(blob: try wrap(CryptoService.generateMasterKey(), with: serverPassword))
        FakeKeyServerProtocol.supportsConditionalWrites = false
        let masterKey = CryptoService.generateMasterKey()

        let outcome = try await reconcile(masterKey: masterKey, hasSynced: true)

        #expect(outcome == .repaired)
        #expect(FakeKeyServerProtocol.lastIfMatch == nil)
        // With no revision to name it can't be conditional, so it asks not to
        // replace. One upgraded since refuses it: the safe way to be wrong.
        #expect(FakeKeyServerProtocol.lastReplace == false)
        #expect(unwrap(try #require(FakeKeyServerProtocol.storedBlob), with: notesPassword) == masterKey)
    }

    /// The server chooses this value, and it goes straight into a header. One
    /// that's unfit counts as a server with no revisions.
    @Test(arguments: ["two\r\nX-Planted: lines", "caf\u{e9}", String(repeating: "x", count: 257)])
    func aRevisionUnfitForAHeaderIsNeverSent(updatedAt: String) async throws {
        FakeKeyServerProtocol.reset(blob: try wrap(CryptoService.generateMasterKey(), with: serverPassword))
        FakeKeyServerProtocol.plantedUpdatedAt = updatedAt

        _ = try await reconcile(masterKey: CryptoService.generateMasterKey(), hasSynced: true)

        #expect(FakeKeyServerProtocol.putCount == 1)
        #expect(FakeKeyServerProtocol.lastIfMatch == nil)
        #expect(FakeKeyServerProtocol.lastReplace == false)
    }

    @Test func anOlderServerStillTakesAFirstUpload() async throws {
        FakeKeyServerProtocol.reset()
        FakeKeyServerProtocol.supportsConditionalWrites = false

        #expect(try await reconcile(masterKey: CryptoService.generateMasterKey(), hasSynced: false) == .published)
    }

    // MARK: - A password change the server hasn't heard about (jottery-rkg9)

    @Test func aFailedKeyUploadAfterAPasswordChangeIsKeptAndReported() async throws {
        let state = try await makeSyncedState()
        let masterKey = try #require(TestVaults.keyData(state))
        FakeKeyServerProtocol.reset(blob: try wrap(masterKey, with: notesPassword))
        FakeKeyServerProtocol.failPuts = true

        #expect(try await !sendKey(masterKey, of: state, under: nextPassword))
        let pending = try #require(try state.syncRepo?.getMetadata()?.pendingWrappedKey)
        #expect(unwrap(pending, with: nextPassword) == masterKey)
    }

    /// The server still has the old blob, which the new password can't open.
    /// That must not read as "changed on another device": this device did it.
    @Test func theNextUnlockUploadsTheKeyAPasswordChangeLeftWaiting() async throws {
        let state = try await makeSyncedState()
        let masterKey = try #require(TestVaults.keyData(state))
        let syncRepo = try #require(state.syncRepo)
        FakeKeyServerProtocol.reset(blob: try wrap(masterKey, with: notesPassword))
        try syncRepo.updateLastSync(at: Date().iso8601)
        try syncRepo.markServerKeyOpened()
        let newPassword = MadeUp.nextPassword
        try syncRepo.savePendingWrappedKey(try wrap(masterKey, with: newPassword))

        #expect(try await runEnvelopeSetup(on: state, password: newPassword))

        #expect(state.accountKeyNotice == nil)
        #expect(try syncRepo.getMetadata()?.pendingWrappedKey == nil)
        #expect(unwrap(try #require(FakeKeyServerProtocol.storedBlob), with: newPassword) == masterKey)
    }

    @Test func aPendingKeyThatStillCantBeUploadedStaysQueued() async throws {
        let state = try await makeSyncedState()
        let masterKey = try #require(TestVaults.keyData(state))
        let syncRepo = try #require(state.syncRepo)
        FakeKeyServerProtocol.reset(blob: try wrap(masterKey, with: notesPassword))
        FakeKeyServerProtocol.failPuts = true
        try syncRepo.markServerKeyOpened()
        try syncRepo.savePendingWrappedKey("waiting")

        #expect(try await !runEnvelopeSetup(on: state, password: notesPassword))

        #expect(try syncRepo.getMetadata()?.pendingWrappedKey == "waiting")
    }

    /// Repairing runs as part of a password unlock's envelope setup.
    @Test func envelopeSetupRepairsTheKeyOnceTheDeviceHasSynced() async throws {
        FakeKeyServerProtocol.reset(blob: try wrap(CryptoService.generateMasterKey(), with: serverPassword))
        let state = try await makeSyncedState()
        let masterKey = try #require(state.keyManager.masterKey)

        #expect(await EnvelopeService.tryEnvelopeSetup(
            appState: state, password: notesPassword, masterKey: masterKey
        ) == false)
        #expect(FakeKeyServerProtocol.putCount == 0)

        try #require(state.syncRepo).updateLastSync(at: Date().iso8601)
        #expect(await EnvelopeService.tryEnvelopeSetup(
            appState: state, password: notesPassword, masterKey: masterKey
        ) == true)

        let blob = try #require(FakeKeyServerProtocol.storedBlob)
        #expect(unwrap(blob, with: notesPassword) == masterKey.withUnsafeBytes { Data($0) })
    }

    /// A vault created on this build is already in envelope format, so the old
    /// "already migrated, nothing to do" shortcut meant a first device never
    /// uploaded anything and every other device got "no wrapped key found".
    @Test func envelopeSetupOnAnEnvelopeVaultUploadsTheMissingKey() async throws {
        FakeKeyServerProtocol.reset()
        let state = try makeState()
        try await state.createVault(password: notesPassword)
        let masterKey = try #require(state.keyManager.masterKey)

        try state.settingsRepo?.updateSync(enabled: true, endpoint: MadeUp.server)
        state.settings.syncEnabled = true
        if var meta = try state.syncRepo?.getMetadata() {
            meta.userId = userId
            try state.syncRepo?.saveMetadata(meta)
        }
        state.syncClient = makeClient()

        let ok = await EnvelopeService.tryEnvelopeSetup(
            appState: state, password: notesPassword, masterKey: masterKey
        )

        #expect(ok == true)
        let blob = try #require(FakeKeyServerProtocol.storedBlob)
        #expect(unwrap(blob, with: notesPassword) == masterKey.withUnsafeBytes { Data($0) })
    }

    /// `sync_metadata.sync_enabled` is created as false and never written. The
    /// envelope code used to gate on it, so no iOS device ever uploaded a key.
    @Test func envelopeSetupDoesNotDependOnTheUnusedMetadataFlag() async throws {
        FakeKeyServerProtocol.reset()
        let state = try makeState()
        try await state.createVault(password: notesPassword)
        let masterKey = try #require(state.keyManager.masterKey)

        state.settings.syncEnabled = true
        var meta = try #require(try state.syncRepo?.getMetadata())
        #expect(meta.syncEnabled == false)  // the column really is left false
        meta.userId = userId
        try state.syncRepo?.saveMetadata(meta)
        state.syncClient = makeClient()

        _ = await EnvelopeService.tryEnvelopeSetup(
            appState: state, password: notesPassword, masterKey: masterKey
        )

        #expect(FakeKeyServerProtocol.storedBlob != nil)
    }

    @Test func envelopeSetupDoesNothingWhenSyncIsOff() async throws {
        FakeKeyServerProtocol.reset()
        let state = try makeState()
        try await state.createVault(password: notesPassword)
        let masterKey = try #require(state.keyManager.masterKey)

        state.settings.syncEnabled = false
        var meta = try #require(try state.syncRepo?.getMetadata())
        meta.userId = userId
        try state.syncRepo?.saveMetadata(meta)
        state.syncClient = makeClient()

        let ok = await EnvelopeService.tryEnvelopeSetup(
            appState: state, password: notesPassword, masterKey: masterKey
        )

        #expect(ok == true)
        #expect(FakeKeyServerProtocol.storedBlob == nil)
        #expect(FakeKeyServerProtocol.putCount == 0)
    }

    /// Settings sync setup runs envelope setup before the app's sync client is
    /// started, so `appState.syncClient` is still nil at that point. Setup used
    /// to skip as "sync not configured", leaving the account without a key
    /// until the next password unlock (never, for Face ID users).
    @Test func envelopeSetupUsesTheClientItIsGivenBeforeSyncHasStarted() async throws {
        FakeKeyServerProtocol.reset()
        let state = try makeState()
        try await state.createVault(password: notesPassword)
        let masterKey = try #require(state.keyManager.masterKey)

        state.settings.syncEnabled = true
        var meta = try #require(try state.syncRepo?.getMetadata())
        meta.userId = userId
        try state.syncRepo?.saveMetadata(meta)
        #expect(state.syncClient == nil)

        let ok = await EnvelopeService.tryEnvelopeSetup(
            appState: state, password: notesPassword, masterKey: masterKey, syncClient: makeClient()
        )

        #expect(ok == true)
        let blob = try #require(FakeKeyServerProtocol.storedBlob)
        #expect(unwrap(blob, with: notesPassword) == masterKey.withUnsafeBytes { Data($0) })
    }

    // MARK: - Second device downloads the key

    @Test func onboardOpensABlobWrappedWithTheNotesPassword() async throws {
        let sharedKey = CryptoService.generateMasterKey()
        FakeKeyServerProtocol.reset(blob: try wrap(sharedKey, with: notesPassword))
        let state = try makeState()
        try await state.createVault(password: notesPassword)

        let key = try await EnvelopeService.onboardFromServer(
            syncClient: makeClient(),
            encryptionRepo: try #require(state.encryptionRepo),
            password: notesPassword,
            userId: userId,
            localPassword: notesPassword
        )

        #expect(key.withUnsafeBytes { Data($0) } == sharedKey)
    }

    @Test func onboardRefusesABlobWrappedWithTheServerPassword() async throws {
        let plantedKey = CryptoService.generateMasterKey()
        FakeKeyServerProtocol.reset(blob: try wrap(plantedKey, with: serverPassword))
        let state = try makeState()
        try await state.createVault(password: notesPassword)
        let keyBefore = TestVaults.keyData(state)

        await #expect(throws: EnvelopeError.cannotUnwrapServerKey) {
            _ = try await EnvelopeService.onboardFromServer(
                syncClient: makeClient(),
                encryptionRepo: try #require(state.encryptionRepo),
                password: notesPassword,
                userId: userId,
                localPassword: notesPassword
            )
        }

        #expect(TestVaults.keyData(state) == keyBefore)
        #expect(await state.verifyVaultPassword(notesPassword) == true)
    }

    @Test func onboardFailsCleanlyWhenThePasswordDoesNotMatch() async throws {
        FakeKeyServerProtocol.reset(blob: try wrap(CryptoService.generateMasterKey(), with: notesPassword))
        let state = try makeState()
        try await state.createVault(password: "some-local-vault-password")

        await #expect(throws: (any Error).self) {
            _ = try await EnvelopeService.onboardFromServer(
                syncClient: makeClient(),
                encryptionRepo: try #require(state.encryptionRepo),
                password: "wrong-notes-password",
                userId: userId,
                localPassword: "wrong-notes-password"
            )
        }

        // The local vault is untouched
        #expect(await state.verifyVaultPassword("some-local-vault-password") == true)
    }

    @Test func onboardReportsAMissingServerKeyDistinctly() async throws {
        FakeKeyServerProtocol.reset()
        let state = try makeState()
        try await state.createVault(password: notesPassword)

        await #expect(throws: EnvelopeError.self) {
            _ = try await EnvelopeService.onboardFromServer(
                syncClient: makeClient(),
                encryptionRepo: try #require(state.encryptionRepo),
                password: notesPassword,
                userId: userId
            )
        }
    }

    // MARK: - Checking the key before anything is created

    /// The connect flow must know, before it creates a vault, whether the
    /// entered password opens the account's key. Fetching and unwrapping is
    /// therefore separate from saving, and a mismatch is its own error.

    @Test func fetchServerKeyReturnsNilWhenTheServerHasNone() async throws {
        FakeKeyServerProtocol.reset()

        let key = try await EnvelopeService.fetchServerKey(
            syncClient: makeClient(), userId: userId, password: notesPassword
        )

        #expect(key == nil)
    }

    @Test func fetchServerKeyOpensABlobWrappedWithTheNotesPassword() async throws {
        let sharedKey = CryptoService.generateMasterKey()
        FakeKeyServerProtocol.reset(blob: try wrap(sharedKey, with: notesPassword))

        let key = try await EnvelopeService.fetchServerKey(
            syncClient: makeClient(), userId: userId, password: notesPassword
        )

        #expect(key == sharedKey)
    }

    @Test func fetchServerKeyRefusesABlobWrappedWithTheServerPassword() async throws {
        FakeKeyServerProtocol.reset(blob: try wrap(CryptoService.generateMasterKey(), with: serverPassword))

        await #expect(throws: EnvelopeError.cannotUnwrapServerKey) {
            _ = try await EnvelopeService.fetchServerKey(
                syncClient: makeClient(), userId: userId, password: notesPassword
            )
        }
    }

    @Test func fetchServerKeyReportsAPasswordMismatchAsItsOwnError() async throws {
        FakeKeyServerProtocol.reset(blob: try wrap(CryptoService.generateMasterKey(), with: notesPassword))

        await #expect(throws: EnvelopeError.cannotUnwrapServerKey) {
            _ = try await EnvelopeService.fetchServerKey(
                syncClient: makeClient(),
                userId: userId,
                password: "wrong-notes-password"
            )
        }
    }

    /// An unreachable server is not the same as "no key" or "wrong password":
    /// treating it as either would let setup carry on with a different key.
    @Test func fetchServerKeyPropagatesServerFailures() async throws {
        FakeKeyServerProtocol.reset(blob: try wrap(CryptoService.generateMasterKey(), with: notesPassword))
        FakeKeyServerProtocol.failGets = true

        do {
            _ = try await EnvelopeService.fetchServerKey(
                syncClient: makeClient(), userId: userId, password: notesPassword
            )
            Issue.record("Expected a server failure to be thrown")
        } catch let error as EnvelopeError {
            Issue.record("Server failure was misreported as \(error)")
        } catch {
            // Expected: a transport / HTTP error
        }
    }

    // MARK: - A device with no vault yet connects to an account

    private func accountKeyForNewVault(notesPassword: String, accountPassword: String) async throws -> Data? {
        try await EnvelopeService.accountKeyForNewVault(
            syncClient: makeClient(),
            userId: userId,
            notesPassword: notesPassword,
            accountPassword: accountPassword
        )
    }

    @Test func aNewDeviceGetsTheKeyTheNotesPasswordOpens() async throws {
        let sharedKey = CryptoService.generateMasterKey()
        FakeKeyServerProtocol.reset(blob: try wrap(sharedKey, with: notesPassword))

        let key = try await accountKeyForNewVault(notesPassword: notesPassword, accountPassword: serverPassword)

        #expect(key == sharedKey)
    }

    /// The attack: the server has the account password from registration, and
    /// it picks the user ID, so it can wrap a key of its own with them and
    /// read everything written under it. This is the only blob it can forge.
    @Test func aNewDeviceRefusesAKeyTheServerCouldHavePlanted() async throws {
        FakeKeyServerProtocol.reset(blob: try wrap(CryptoService.generateMasterKey(), with: serverPassword))

        await #expect(throws: SyncSetupError.encryptionPasswordMismatch) {
            _ = try await accountKeyForNewVault(notesPassword: notesPassword, accountPassword: serverPassword)
        }
    }

    /// Being refused would stop these users adding a device at all. The match
    /// is an existing vault's, so the app warns about it instead.
    @Test func aNewDeviceCanJoinAnAccountWhoseNotesPasswordMatchesTheAccountPassword() async throws {
        let sharedKey = CryptoService.generateMasterKey()
        FakeKeyServerProtocol.reset(blob: try wrap(sharedKey, with: serverPassword))

        let key = try await accountKeyForNewVault(notesPassword: serverPassword, accountPassword: serverPassword)

        #expect(key == sharedKey)
    }

    @Test func aNewVaultCantChooseANotesPasswordMatchingTheAccountPassword() async throws {
        FakeKeyServerProtocol.reset()

        await #expect(throws: SyncSetupError.notesPasswordMatchesAccountPassword) {
            _ = try await accountKeyForNewVault(notesPassword: serverPassword, accountPassword: serverPassword)
        }
    }

    @Test func aShortPasswordCanOpenAnAccountsExistingKey() async throws {
        let sharedKey = CryptoService.generateMasterKey()
        FakeKeyServerProtocol.reset(blob: try wrap(sharedKey, with: "short"))

        // It's the account's password already: existing passwords keep working.
        let key = try await accountKeyForNewVault(notesPassword: "short", accountPassword: serverPassword)

        #expect(key == sharedKey)
    }

    @Test func aShortPasswordCantStartANewAccountKey() async throws {
        FakeKeyServerProtocol.reset()

        await #expect(throws: SyncSetupError.notesPasswordTooShort) {
            _ = try await accountKeyForNewVault(notesPassword: "short", accountPassword: serverPassword)
        }
    }

    @Test func aLongEnoughPasswordCanStartANewAccountKey() async throws {
        FakeKeyServerProtocol.reset()

        let key = try await accountKeyForNewVault(notesPassword: notesPassword, accountPassword: serverPassword)

        #expect(key == nil)
    }

    @Test func adoptServerKeySavesTheKeyUnderTheLocalPassword() async throws {
        let sharedKey = CryptoService.generateMasterKey()
        let state = try makeState()
        try await state.createVault(password: "throwaway-vault-password")

        let key = try EnvelopeService.adoptServerKey(
            sharedKey,
            encryptionRepo: try #require(state.encryptionRepo),
            localPassword: notesPassword
        )

        #expect(key.withUnsafeBytes { Data($0) } == sharedKey)
        #expect(await state.verifyVaultPassword(notesPassword) == true)
        #expect(await state.verifyVaultPassword("throwaway-vault-password") == false)
    }

    // MARK: - Settings sync setup: don't join an account with a different key

    /// A device that already has a vault (envelope format) and connects to an
    /// existing account must have the same master key as the account. If it
    /// does not, syncing would leave notes unreadable in both directions, so
    /// the check refuses before anything is saved.

    @Test func accountKeyCheckReportsWhenTheServerHasNoKey() async throws {
        FakeKeyServerProtocol.reset()

        let status = try await EnvelopeService.checkAccountKey(
            syncClient: makeClient(),
            userId: userId,
            password: notesPassword,
            localMasterKeyData: CryptoService.generateMasterKey()
        )

        #expect(status == .noServerKey)
    }

    @Test func accountKeyCheckAcceptsTheSameKey() async throws {
        let sharedKey = CryptoService.generateMasterKey()
        FakeKeyServerProtocol.reset(blob: try wrap(sharedKey, with: notesPassword))

        let status = try await EnvelopeService.checkAccountKey(
            syncClient: makeClient(),
            userId: userId,
            password: notesPassword,
            localMasterKeyData: sharedKey
        )

        #expect(status == .matchesLocalKey)
    }

    @Test func accountKeyCheckReportsADifferentKeyWithTheAccountKey() async throws {
        let accountKey = CryptoService.generateMasterKey()
        FakeKeyServerProtocol.reset(blob: try wrap(accountKey, with: notesPassword))

        let status = try await EnvelopeService.checkAccountKey(
            syncClient: makeClient(),
            userId: userId,
            password: notesPassword,
            localMasterKeyData: CryptoService.generateMasterKey()
        )

        // The unwrapped key comes back, so the caller can merge onto it.
        #expect(status == .differs(accountKey: accountKey))
    }

    /// This status is what offers to re-encrypt a whole vault onto the account's
    /// key, so a key the server could have planted must never reach it.
    @Test func accountKeyCheckRefusesADifferentKeyWrappedWithTheServerPassword() async throws {
        FakeKeyServerProtocol.reset(blob: try wrap(CryptoService.generateMasterKey(), with: serverPassword))

        await #expect(throws: EnvelopeError.cannotUnwrapServerKey) {
            _ = try await EnvelopeService.checkAccountKey(
                syncClient: makeClient(),
                userId: userId,
                password: notesPassword,
                localMasterKeyData: CryptoService.generateMasterKey()
            )
        }
    }

    @Test func accountKeyCheckReportsAnUnreadableKeyDistinctly() async throws {
        FakeKeyServerProtocol.reset(blob: try wrap(CryptoService.generateMasterKey(), with: "some-other-notes-password"))

        await #expect(throws: EnvelopeError.cannotUnwrapServerKey) {
            _ = try await EnvelopeService.checkAccountKey(
                syncClient: makeClient(),
                userId: userId,
                password: notesPassword,
                localMasterKeyData: CryptoService.generateMasterKey()
            )
        }
    }

    @Test func accountKeyCheckPropagatesServerFailures() async throws {
        FakeKeyServerProtocol.reset()
        FakeKeyServerProtocol.failGets = true

        do {
            _ = try await EnvelopeService.checkAccountKey(
                syncClient: makeClient(),
                userId: userId,
                password: notesPassword,
                localMasterKeyData: CryptoService.generateMasterKey()
            )
            Issue.record("Expected a server failure to be thrown")
        } catch let error as EnvelopeError {
            Issue.record("Server failure was misreported as \(error)")
        } catch {
            // Expected: a transport / HTTP error
        }
    }

    // MARK: - A refused join leaves no device behind

    /// The check runs after the device has been registered (or cloned) on the
    /// account, because the key can only be fetched with the device's API key.
    /// A refusal must revoke that device again, or every failed attempt leaves
    /// an orphan on the account.

    @Test func joiningCheckKeepsTheDeviceWhenTheKeyDiffers() async throws {
        let accountKey = CryptoService.generateMasterKey()
        FakeKeyServerProtocol.reset(blob: try wrap(accountKey, with: notesPassword))

        let status = try await EnvelopeService.checkAccountKeyForNewDevice(
            syncClient: makeClient(),
            userId: userId,
            password: notesPassword,
            localMasterKeyData: CryptoService.generateMasterKey()
        )

        // The user may still choose to merge, so the device is not revoked
        // here; SyncSetupView revokes it if they decline.
        #expect(status == .differs(accountKey: accountKey))
        #expect(FakeKeyServerProtocol.deleteCount == 0)
    }

    @Test func joiningCheckRevokesTheDeviceWhenTheKeyIsUnreadable() async throws {
        FakeKeyServerProtocol.reset(blob: try wrap(CryptoService.generateMasterKey(), with: "some-other-notes-password"))

        await #expect(throws: EnvelopeError.cannotUnwrapServerKey) {
            _ = try await EnvelopeService.checkAccountKeyForNewDevice(
                syncClient: makeClient(),
                userId: userId,
                password: notesPassword,
                localMasterKeyData: CryptoService.generateMasterKey()
            )
        }
        #expect(FakeKeyServerProtocol.deleteCount == 1)
    }

    @Test func joiningCheckRevokesTheDeviceWhenTheServerFails() async throws {
        FakeKeyServerProtocol.reset()
        FakeKeyServerProtocol.failGets = true

        await #expect(throws: (any Error).self) {
            _ = try await EnvelopeService.checkAccountKeyForNewDevice(
                syncClient: makeClient(),
                userId: userId,
                password: notesPassword,
                localMasterKeyData: CryptoService.generateMasterKey()
            )
        }
        #expect(FakeKeyServerProtocol.deleteCount == 1)
    }

    @Test func joiningCheckKeepsTheDeviceWhenTheKeyMatches() async throws {
        let sharedKey = CryptoService.generateMasterKey()
        FakeKeyServerProtocol.reset(blob: try wrap(sharedKey, with: notesPassword))

        let status = try await EnvelopeService.checkAccountKeyForNewDevice(
            syncClient: makeClient(),
            userId: userId,
            password: notesPassword,
            localMasterKeyData: sharedKey
        )

        #expect(status == .matchesLocalKey)
        #expect(FakeKeyServerProtocol.deleteCount == 0)
    }

    @Test func joiningCheckKeepsTheDeviceWhenTheServerHasNoKey() async throws {
        FakeKeyServerProtocol.reset()

        let status = try await EnvelopeService.checkAccountKeyForNewDevice(
            syncClient: makeClient(),
            userId: userId,
            password: notesPassword,
            localMasterKeyData: CryptoService.generateMasterKey()
        )

        #expect(status == .noServerKey)
        #expect(FakeKeyServerProtocol.deleteCount == 0)
    }

    // MARK: - Face ID unlock: publish a missing key (jottery-x40w)

    /// Envelope setup publishes a missing server key on password unlock, but a
    /// Face ID unlock has no password to wrap it with. A device that only ever
    /// uses Face ID would never publish, so other devices could never connect.
    /// After Face ID, the app checks the server (no password needed) and asks
    /// for the notes password once if the key is missing.

    /// An unlocked vault with sync on, as a Face ID unlock leaves it.
    private func makeSyncedState() async throws -> AppState {
        let state = try makeState()
        try await state.createVault(password: notesPassword)
        state.settings.syncEnabled = true
        var meta = try #require(try state.syncRepo?.getMetadata())
        meta.userId = userId
        try state.syncRepo?.saveMetadata(meta)
        state.syncClient = makeClient()
        return state
    }

    @Test func faceIDUnlockAsksForThePasswordWhenTheServerHasNoKey() async throws {
        FakeKeyServerProtocol.reset()
        let state = try await makeSyncedState()

        await state.checkAccountKeyAfterBiometricUnlock()

        #expect(state.needsNotesPasswordForAccountKey)
        #expect(FakeKeyServerProtocol.putCount == 0)  // nothing published without the password
    }

    @Test func faceIDUnlockDoesNotAskWhenTheServerHasAKey() async throws {
        FakeKeyServerProtocol.reset(blob: try wrap(CryptoService.generateMasterKey(), with: notesPassword))
        let state = try await makeSyncedState()

        await state.checkAccountKeyAfterBiometricUnlock()

        #expect(!state.needsNotesPasswordForAccountKey)
    }

    @Test func faceIDUnlockDoesNotAskWhenTheServerFails() async throws {
        FakeKeyServerProtocol.reset()
        FakeKeyServerProtocol.failGets = true
        let state = try await makeSyncedState()

        await state.checkAccountKeyAfterBiometricUnlock()

        #expect(!state.needsNotesPasswordForAccountKey)  // offline: try again next unlock
    }

    @Test func faceIDUnlockDoesNotAskWhenSyncIsOff() async throws {
        FakeKeyServerProtocol.reset()
        let state = try await makeSyncedState()
        state.settings.syncEnabled = false

        await state.checkAccountKeyAfterBiometricUnlock()

        #expect(!state.needsNotesPasswordForAccountKey)
    }

    @Test func faceIDUnlockDoesNotAskWithoutAUserId() async throws {
        FakeKeyServerProtocol.reset()
        let state = try await makeSyncedState()
        var meta = try #require(try state.syncRepo?.getMetadata())
        meta.userId = nil
        try state.syncRepo?.saveMetadata(meta)

        await state.checkAccountKeyAfterBiometricUnlock()

        #expect(!state.needsNotesPasswordForAccountKey)  // the key can't be wrapped without it
    }

    @Test func publishingWithTheNotesPasswordUploadsTheKey() async throws {
        FakeKeyServerProtocol.reset()
        let state = try await makeSyncedState()
        let masterKey = try #require(state.keyManager.masterKey)
        state.needsNotesPasswordForAccountKey = true

        let result = await state.publishMissingAccountKey(password: notesPassword)

        #expect(result == .published)
        #expect(!state.needsNotesPasswordForAccountKey)
        let blob = try #require(FakeKeyServerProtocol.storedBlob)
        #expect(unwrap(blob, with: notesPassword) == masterKey.withUnsafeBytes { Data($0) })
    }

    @Test func publishingWithAWrongPasswordUploadsNothing() async throws {
        FakeKeyServerProtocol.reset()
        let state = try await makeSyncedState()
        state.needsNotesPasswordForAccountKey = true

        let result = await state.publishMissingAccountKey(password: "not-the-notes-password")

        #expect(result == .wrongPassword)
        #expect(FakeKeyServerProtocol.putCount == 0)
        #expect(FakeKeyServerProtocol.storedBlob == nil)
    }

    @Test func publishingReportsAnUploadFailure() async throws {
        FakeKeyServerProtocol.reset()
        FakeKeyServerProtocol.failPuts = true
        let state = try await makeSyncedState()

        let result = await state.publishMissingAccountKey(password: notesPassword)

        #expect(result == .failed)
        #expect(FakeKeyServerProtocol.storedBlob == nil)
    }

    @Test func lockingClearsThePendingPasswordPrompt() async throws {
        FakeKeyServerProtocol.reset()
        let state = try await makeSyncedState()
        state.needsNotesPasswordForAccountKey = true

        state.lock()

        #expect(!state.needsNotesPasswordForAccountKey)
    }

    // MARK: - Legacy vault onto an existing account key (jottery-crh5)

    /// A legacy vault joining an account that already has a key must move onto
    /// that key. This used to save the server key as the vault's key first and
    /// then re-encrypt with a loop that skipped failures, so any skipped note
    /// was left under the old key and became unreadable. Moving uploads the
    /// whole vault under that key, so it waits for the user to agree.

    /// A legacy vault with one note, sync on, and a user ID, as unlock leaves it.
    private func makeSyncedLegacyVault() async throws -> AppState {
        let state = try await TestVaults.makeLegacyVault(password: notesPassword)
        _ = try state.createNote(content: "legacy note", tags: ["old"])
        state.settings.syncEnabled = true
        var meta = try #require(try state.syncRepo?.getMetadata())
        meta.userId = userId
        try state.syncRepo?.saveMetadata(meta)
        state.syncClient = makeClient()
        return state
    }

    @Test func aLegacyVaultIsNeverMovedOntoTheAccountKeyUnasked() async throws {
        let accountKey = CryptoService.generateMasterKey()
        FakeKeyServerProtocol.reset(blob: try wrap(accountKey, with: notesPassword))
        let state = try await makeSyncedLegacyVault()
        let keyBefore = TestVaults.keyData(state)
        let before = try TestVaults.snapshot(state)

        let ok = await EnvelopeService.tryEnvelopeSetup(
            appState: state, password: notesPassword, masterKey: try #require(state.keyManager.masterKey)
        )

        #expect(ok)
        #expect(state.pendingAccountKeyMerge?.accountKey == accountKey)
        #expect(TestVaults.keyData(state) == keyBefore)
        #expect(try TestVaults.snapshot(state) == before)
    }

    @Test func aLegacyVaultMovesOntoTheAccountKeyOnceTheUserAgrees() async throws {
        let accountKey = CryptoService.generateMasterKey()
        FakeKeyServerProtocol.reset(blob: try wrap(accountKey, with: notesPassword))
        let state = try await makeSyncedLegacyVault()

        await EnvelopeService.tryEnvelopeSetup(
            appState: state, password: notesPassword, masterKey: try #require(state.keyManager.masterKey)
        )
        await state.mergeOntoAccountKey(try #require(state.pendingAccountKeyMerge))

        #expect(state.pendingAccountKeyMerge == nil)
        #expect(TestVaults.keyData(state) == accountKey)
        #expect(try state.encryptionRepo?.get()?.envelopeVersion == 1)
        #expect(state.notes.map(\.content) == ["legacy note"])
        #expect(FakeKeyServerProtocol.putCount == 0)  // the account's key is never replaced

        state.settings.syncEnabled = false
        state.lock()
        try await state.unlock(password: notesPassword)
        #expect(TestVaults.keyData(state) == accountKey)
        #expect(state.notes.map(\.content) == ["legacy note"])
    }

    @Test func aLegacyVaultIsNotMovedOntoAKeyTheServerCouldHavePlanted() async throws {
        FakeKeyServerProtocol.reset(blob: try wrap(CryptoService.generateMasterKey(), with: serverPassword))
        let state = try await makeSyncedLegacyVault()
        let before = try TestVaults.snapshot(state)

        let ok = await EnvelopeService.tryEnvelopeSetup(
            appState: state, password: notesPassword, masterKey: try #require(state.keyManager.masterKey)
        )

        #expect(!ok)
        #expect(state.pendingAccountKeyMerge == nil)
        #expect(FakeKeyServerProtocol.putCount == 0)
        #expect(try TestVaults.snapshot(state) == before)
    }

    @Test func aLegacyVaultThatHasSyncedRepairsAKeyItCantOpen() async throws {
        FakeKeyServerProtocol.reset(blob: try wrap(CryptoService.generateMasterKey(), with: serverPassword))
        let state = try await makeSyncedLegacyVault()
        let masterKey = try #require(TestVaults.keyData(state))
        try #require(state.syncRepo).updateLastSync(at: Date().iso8601)

        let ok = await EnvelopeService.tryEnvelopeSetup(
            appState: state, password: notesPassword, masterKey: try #require(state.keyManager.masterKey)
        )

        #expect(ok)
        #expect(state.pendingAccountKeyMerge == nil)
        #expect(TestVaults.keyData(state) == masterKey)  // the vault stays on its own key
        #expect(unwrap(try #require(FakeKeyServerProtocol.storedBlob), with: notesPassword) == masterKey)
    }

    @Test func lockingForgetsAPendingMerge() async throws {
        FakeKeyServerProtocol.reset(blob: try wrap(CryptoService.generateMasterKey(), with: notesPassword))
        let state = try await makeSyncedLegacyVault()
        await EnvelopeService.tryEnvelopeSetup(
            appState: state, password: notesPassword, masterKey: try #require(state.keyManager.masterKey)
        )
        #expect(state.pendingAccountKeyMerge != nil)

        state.lock()

        #expect(state.pendingAccountKeyMerge == nil)
    }

    // MARK: - Leaving the account while its server is asked

    enum Leaving: CaseIterable, Sendable {
        case forGood, forAnother

        func act(_ sync: SyncRepository) {
            try? sync.clearAccount()
            if self == .forAnother { try? sync.beginAccount(userId: "another") }
        }
    }

    enum FoundKey: CaseIterable, Sendable { case another, thisVaults, none, unreadable, changedElsewhere }

    /// What the old account's server says is no concern of the next one: its key isn't offered, nothing is
    /// sent there any more, and the new account's key doesn't count as opened.
    @Test(arguments: FoundKey.allCases, Leaving.allCases)
    func aKeyFoundForAnAccountThatWasLeftCountsForNothing(found: FoundKey, leaving: Leaving) async throws {
        for isLegacy in [true, false] {
            let state = try await isLegacy ? makeSyncedLegacyVault() : makeSyncedState()
            let sync = try #require(state.syncRepo)
            try sync.updateLastSync(at: "2026-12-31T10:00:00Z")
            if found == .changedElsewhere { try sync.markServerKeyOpened() }
            let blob: String? = switch found {
            case .another: try wrap(CryptoService.generateMasterKey(), with: notesPassword)
            case .thisVaults: try wrap(try #require(TestVaults.keyData(state)), with: notesPassword)
            case .none: nil
            case .unreadable, .changedElsewhere: try wrap(CryptoService.generateMasterKey(), with: serverPassword)
            }
            FakeKeyServerProtocol.reset(blob: blob)
            FakeKeyServerProtocol.beforeNextGet = { leaving.act(sync) }
            let salt = try state.encryptionRepo?.get()?.salt

            #expect(try await !runEnvelopeSetup(on: state, password: notesPassword))
            #expect(state.pendingAccountKeyMerge == nil && state.accountKeyNotice == nil)
            #expect(try sync.getMetadata()?.serverKeyOpened == false)
            #expect(try state.encryptionRepo?.get()?.salt == salt)
            // A vault of today's format had its key wrapped for the old account already
            if isLegacy { #expect(FakeKeyServerProtocol.putCount == 0) }
        }
    }

    @Test(arguments: [true, false], Leaving.allCases)
    func aKeySentToAnAccountThatWasLeftCountsForNothing(isRefused: Bool, leaving: Leaving) async throws {
        let state = try await makeSyncedLegacyVault()
        let sync = try #require(state.syncRepo)
        try sync.updateLastSync(at: "2026-12-31T10:00:00Z")
        let theirs = try wrap(CryptoService.generateMasterKey(), with: "changed-on-another-device")
        FakeKeyServerProtocol.reset(blob: try wrap(CryptoService.generateMasterKey(), with: serverPassword))
        FakeKeyServerProtocol.beforeNextPut = {
            if isRefused { FakeKeyServerProtocol.storedBlob = theirs }
            leaving.act(sync)
        }

        #expect(try await !runEnvelopeSetup(on: state, password: notesPassword))
        #expect(FakeKeyServerProtocol.putCount == 1 && state.accountKeyNotice == nil)
        #expect(try sync.getMetadata()?.serverKeyOpened == false)
    }

    /// The vault has another key or password by the time the answer comes. The old one can't open it any more.
    @Test(arguments: [true, false]) func aVaultMovedToAnotherKeyMeanwhileKeepsIt(isUpload: Bool) async throws {
        let state = try await makeSyncedLegacyVault()
        let db = try #require(state.db)
        FakeKeyServerProtocol.reset(blob: isUpload ? nil : try wrap(try #require(TestVaults.keyData(state)), with: notesPassword))
        let move: @Sendable () -> Void = {
            try? db.dbPool.write { try $0.execute(sql: "UPDATE encryption_metadata SET salt = 'another'") }
        }
        if isUpload { FakeKeyServerProtocol.beforeNextPut = move } else { FakeKeyServerProtocol.beforeNextGet = move }

        #expect(try await !runEnvelopeSetup(on: state, password: notesPassword))
        let kept = try #require(try state.encryptionRepo?.get())
        #expect(kept.salt == "another" && kept.envelopeVersion == nil && kept.localWrappedMaster == nil)
        // The server's is another key than this vault has now, and can still be repaired
        #expect(try state.syncRepo?.getMetadata()?.serverKeyOpened == false)
    }

    // MARK: - The password is changed while the server is asked

    private let nextPassword = MadeUp.nextPassword

    enum Moment: CaseIterable, Sendable { case asked, uploading }

    /// To run as a request arrives: the user changes the password, which is done before there's an answer.
    private func passwordChange(_ state: AppState) -> @Sendable () -> Void {
        let (old, new) = (notesPassword, nextPassword)
        return {
            let isDone = DispatchSemaphore(value: 0)
            Task { @MainActor in
                do { try await state.changePassword(currentPassword: old, newPassword: new) } catch { Issue.record(error) }
                isDone.signal()
            }
            isDone.wait()
        }
    }

    private func isSettled(_ state: AppState) async throws -> Bool {
        let turns = try #require(state.db).syncTurns
        return await waitUntil { !turns.isVersion1Running }
    }

    /// What was made with the old password or the old key locks the vault if it's stored now, and the
    /// account if it's uploaded.
    @Test(arguments: Moment.allCases, [true, false])
    func aPasswordChangedWhileTheServerIsAskedOpensTheNotes(moment: Moment, isRepair: Bool) async throws {
        let state = try await makeSyncedLegacyVault()
        let sync = try #require(state.syncRepo)
        try sync.updateLastSync(at: "2026-12-31T10:00:00Z")
        FakeKeyServerProtocol.reset(blob: isRepair ? try wrap(CryptoService.generateMasterKey(), with: serverPassword) : nil)
        let change = passwordChange(state)
        if moment == .asked { FakeKeyServerProtocol.beforeNextGet = change } else { FakeKeyServerProtocol.beforeNextPut = change }

        _ = try await runEnvelopeSetup(on: state, password: notesPassword)
        #expect(try await isSettled(state))
        // What was on its way as the password changed can still have reached the server
        let sentOld = FakeKeyServerProtocol.putBlobs.count { unwrap($0, with: notesPassword) != nil }
        #expect(sentOld == (moment == .asked ? 0 : 1))

        state.lock()
        await #expect(throws: AppStateError.wrongPassword) { try await state.unlock(password: notesPassword) }
        try await state.unlock(password: nextPassword)
        #expect(state.notes.map(\.content) == ["legacy note"])
        // And the next time, the server gets the key that the vault has now
        state.syncClient = makeClient()
        _ = try await runEnvelopeSetup(on: state, password: nextPassword)
        #expect(try await isSettled(state))
        #expect(unwrap(try #require(FakeKeyServerProtocol.storedBlob), with: nextPassword) == TestVaults.keyData(state))
        #expect(state.accountKeyNotice == nil)
    }

    /// It says nothing about the vault as it is now: once it counted as opened, this device would never
    /// repair it, and the question would come with the old password.
    @Test(arguments: [true, false])
    func aKeyThatTheOldPasswordOpensCountsForNothingAfterTheChange(isThisVaults: Bool) async throws {
        let state = try await makeSyncedLegacyVault()
        let key = isThisVaults ? try #require(TestVaults.keyData(state)) : CryptoService.generateMasterKey()
        FakeKeyServerProtocol.reset(blob: try wrap(key, with: notesPassword))
        FakeKeyServerProtocol.beforeNextGet = passwordChange(state)

        #expect(try await !runEnvelopeSetup(on: state, password: notesPassword))
        #expect(try await isSettled(state))
        #expect(state.pendingAccountKeyMerge == nil && state.accountKeyNotice == nil)
        #expect(try state.syncRepo?.getMetadata()?.serverKeyOpened == false)
        #expect(await state.verifyVaultPassword(nextPassword))
    }

    @Test func nothingGoesUpWhileTheNotesAreEncryptedAnew() async throws {
        let state = try await makeSyncedLegacyVault()
        FakeKeyServerProtocol.reset()
        let (gate, isDone) = (AsyncGate(), AsyncGate())
        let begun = DispatchSemaphore(value: 0)
        state.willReKey = { begun.signal(); await gate.wait() }
        let (old, new) = (notesPassword, nextPassword)
        FakeKeyServerProtocol.beforeNextGet = { @Sendable in
            Task { @MainActor in
                do { try await state.changePassword(currentPassword: old, newPassword: new) } catch { Issue.record(error) }
                await isDone.open()
            }
            begun.wait()
        }

        #expect(try await !runEnvelopeSetup(on: state, password: notesPassword))
        #expect(FakeKeyServerProtocol.putCount == 0)
        #expect(try state.syncRepo?.getMetadata()?.serverKeyOpened == false)
        // Nor is the password changed twice at once
        await #expect(throws: AppStateError.passwordNotChanged) {
            try await state.changePassword(currentPassword: notesPassword, newPassword: "yet-another-password")
        }
        await gate.open()
        await isDone.wait()
        #expect(try await isSettled(state))
        state.lock()
        try await state.unlock(password: nextPassword)
        #expect(state.notes.map(\.content) == ["legacy note"])
    }

    /// Such a vault keeps its key, so it isn't locked out. But the old password would open the account.
    @Test(arguments: [true, false]) func theOldPasswordOpensNoKeySentAfterItWasChanged(isRepair: Bool) async throws {
        let state = try await makeSyncedState()
        let sync = try #require(state.syncRepo)
        try sync.updateLastSync(at: "2026-12-31T10:00:00Z")
        FakeKeyServerProtocol.reset(blob: isRepair ? try wrap(CryptoService.generateMasterKey(), with: serverPassword) : nil)
        FakeKeyServerProtocol.beforeNextGet = passwordChange(state)

        _ = try await runEnvelopeSetup(on: state, password: notesPassword)
        #expect(await waitUntil { (try? sync.getMetadata())?.serverKeyOpened == true })
        #expect(try await isSettled(state))
        #expect(FakeKeyServerProtocol.putBlobs.allSatisfy { unwrap($0, with: notesPassword) == nil })
        #expect(unwrap(try #require(FakeKeyServerProtocol.storedBlob), with: nextPassword) == TestVaults.keyData(state))
        // It was this device that changed it
        #expect(state.accountKeyNotice == nil)
    }

    /// The new key is on the server by the time it's read, and the old password doesn't open that.
    @Test func aPasswordChangedHereIsNotSaidToBeChangedElsewhere() async throws {
        let state = try await makeSyncedState()
        let (sync, db) = (try #require(state.syncRepo), try #require(state.db))
        let key = try #require(TestVaults.keyData(state))
        try sync.markServerKeyOpened()
        FakeKeyServerProtocol.reset(blob: try wrap(key, with: notesPassword))
        let changed = try wrap(key, with: nextPassword)
        FakeKeyServerProtocol.beforeNextGet = { @Sendable in
            try? db.dbPool.write { try $0.execute(sql: "UPDATE encryption_metadata SET device_salt = 'another'") }
            FakeKeyServerProtocol.storedBlob = changed
        }
        #expect(try await !runEnvelopeSetup(on: state, password: notesPassword))
        #expect(state.accountKeyNotice == nil)
        #expect(FakeKeyServerProtocol.storedBlob == changed)
    }

    /// The question can wait behind a sheet, the one where the password is changed too.
    @Test func aVaultMovedOntoTheAccountsKeyLaterOpensWithThePasswordOfThen() async throws {
        FakeKeyServerProtocol.reset(blob: try wrap(CryptoService.generateMasterKey(), with: notesPassword))
        let state = try await makeSyncedLegacyVault()
        #expect(try await runEnvelopeSetup(on: state, password: notesPassword))
        #expect(state.pendingAccountKeyMerge != nil)
        try await state.changePassword(currentPassword: notesPassword, newPassword: nextPassword)
        #expect(try await isSettled(state))

        let pending = try #require(state.pendingAccountKeyMerge)
        await state.mergeOntoAccountKey(pending)
        #expect(TestVaults.keyData(state) == pending.accountKey)
        await state.keySending?.value
        state.lock()
        try await state.unlock(password: nextPassword)
        #expect(state.notes.map(\.content) == ["legacy note"])
    }

    /// The answer can come as soon as nothing keeps it from being carried out, and before the notes are
    /// read again. With the old password, the vault would open with that.
    @Test func aMergeCannotBeAnsweredWithThePasswordFromBeforeAChange() async throws {
        FakeKeyServerProtocol.reset(blob: try wrap(CryptoService.generateMasterKey(), with: notesPassword))
        let state = try await makeSyncedLegacyVault()
        #expect(try await runEnvelopeSetup(on: state, password: notesPassword))
        let found = OSAllocatedUnfairLock(initialState: [String?]())
        state.willReKey = { @Sendable in
            await MainActor.run {
                withObservationTracking { _ = state.isReKeying } onChange: {
                    let password = MainActor.assumeIsolated { state.pendingAccountKeyMerge?.notesPassword }
                    found.withLock { $0.append(password) }
                }
            }
        }
        try await state.changePassword(currentPassword: notesPassword, newPassword: nextPassword)
        #expect(found.withLock { $0 } == [nextPassword])
    }

    /// The server has that key wrapped with the old password. A new device would need that, and every unlock
    /// here would say that the password had been changed on another device.
    @Test(arguments: [true, false]) func theAccountsKeyGetsThePasswordChangedBeforeTheMerge(isReached: Bool) async throws {
        FakeKeyServerProtocol.reset(blob: try wrap(CryptoService.generateMasterKey(), with: notesPassword))
        let state = try await makeSyncedLegacyVault()
        let sync = try #require(state.syncRepo)
        #expect(try await runEnvelopeSetup(on: state, password: notesPassword))
        try await state.changePassword(currentPassword: notesPassword, newPassword: nextPassword)
        // Whatever the change has begun gets its turn on the main actor first
        await Task {}.value
        #expect(try await isSettled(state))
        #expect(state.accountKeyNotice == nil)

        FakeKeyServerProtocol.failPuts = !isReached
        let pending = try #require(state.pendingAccountKeyMerge)
        await state.mergeOntoAccountKey(pending)
        await state.keySending?.value
        #expect(FakeKeyServerProtocol.putCount == 1)
        #expect(state.userErrorMessage == (isReached ? nil : L.changePasswordServerKeyPending))
        let kept = try sync.getMetadata()?.pendingWrappedKey
        #expect(try unwrap(#require(isReached ? FakeKeyServerProtocol.storedBlob : kept), with: nextPassword) == pending.accountKey)

        FakeKeyServerProtocol.failPuts = false
        #expect(try await runEnvelopeSetup(on: state, password: nextPassword))
        #expect(try state.accountKeyNotice == nil && sync.getMetadata()?.pendingWrappedKey == nil)
        #expect(unwrap(try #require(FakeKeyServerProtocol.storedBlob), with: nextPassword) == pending.accountKey)
    }

    /// The password that opened the account's key is still the vault's.
    @Test func aMergeAloneSendsNoKey() async throws {
        FakeKeyServerProtocol.reset(blob: try wrap(CryptoService.generateMasterKey(), with: notesPassword))
        let state = try await makeSyncedLegacyVault()
        #expect(try await runEnvelopeSetup(on: state, password: notesPassword))
        await state.mergeOntoAccountKey(try #require(state.pendingAccountKeyMerge))
        #expect(try await runEnvelopeSetup(on: state, password: notesPassword))
        #expect(FakeKeyServerProtocol.putCount == 0 && state.accountKeyNotice == nil)
    }

    /// The notes are encrypted anew from what was read before a wait.
    @Test(arguments: [true, false]) func aVaultThatGotAnotherKeyMeanwhileIsNotReKeyed(isMerge: Bool) async throws {
        FakeKeyServerProtocol.reset()
        let state = try await makeSyncedLegacyVault()
        let db = try #require(state.db)
        state.willReKey = { try? await db.dbPool.write { try $0.execute(sql: "UPDATE encryption_metadata SET salt = 'another'") } }
        await #expect(throws: isMerge ? AppStateError.vaultBusy : .passwordNotChanged) {
            if isMerge {
                try await state.switchVaultToMasterKey(CryptoService.generateMasterKey(), notesPassword: notesPassword)
            } else {
                try await state.changePassword(currentPassword: notesPassword, newPassword: nextPassword)
            }
        }
        #expect(try state.encryptionRepo?.get()?.salt == "another")
        #expect(!state.isReKeying)
    }

    /// The password is changed again while the key of the last change goes up.
    @Test func aKeyThatWaitsIsNotForgottenAsAnOlderOneGoesUp() async throws {
        let state = try await makeSyncedState()
        let sync = try #require(state.syncRepo)
        FakeKeyServerProtocol.reset()
        try sync.savePendingWrappedKey("older")
        FakeKeyServerProtocol.beforeNextPut = { @Sendable in try? sync.savePendingWrappedKey("newer") }
        try await EnvelopeService.flushPendingWrappedKey(syncClient: makeClient(), syncRepo: sync)
        #expect(FakeKeyServerProtocol.storedBlob == "older")
        #expect(try sync.getMetadata()?.pendingWrappedKey == "newer")
    }

    /// The server keeps the one that comes last, and this device takes that for the newest: a new device
    /// would need the password before the last.
    @Test func anOlderKeyDoesNotReachTheServerAfterANewerOne() async throws {
        let state = try await makeSyncedState()
        let sync = try #require(state.syncRepo)
        SlowKeyServerProtocol.reset()
        let configuration = URLSessionConfiguration.ephemeral
        configuration.protocolClasses = [SlowKeyServerProtocol.self]
        let client = SyncClient(endpoint: MadeUp.server, apiKey: "device-key", configuration: configuration)

        try sync.savePendingWrappedKey("older")
        let older = Task { try await EnvelopeService.flushPendingWrappedKey(syncClient: client, syncRepo: sync) }
        try #require(await waitUntil { SlowKeyServerProtocol.isHolding })
        try sync.savePendingWrappedKey("newer")
        let newer = Task { try await EnvelopeService.flushPendingWrappedKey(syncClient: client, syncRepo: sync) }
        // It has overtaken the older one, or waits for it
        try #require(await waitUntil { SlowKeyServerProtocol.kept == ["newer"] || sync.db.syncTurns.keysInLine == 2 })
        SlowKeyServerProtocol.letFirstLand()
        try await older.value
        try await newer.value
        #expect(SlowKeyServerProtocol.kept == ["older", "newer"])
        #expect(try sync.getMetadata()?.pendingWrappedKey == nil)
    }

    /// The server of an account that was left can take a minute to be given up on. The next one has its own.
    @Test func aKeyForAnAccountThatWasLeftHoldsNoOtherUp() async throws {
        let state = try await makeSyncedState()
        let sync = try #require(state.syncRepo)
        SlowKeyServerProtocol.reset()
        let configuration = URLSessionConfiguration.ephemeral
        configuration.protocolClasses = [SlowKeyServerProtocol.self]
        let client = SyncClient(endpoint: MadeUp.server, apiKey: "device-key", configuration: configuration)
        func send() -> Task<Void, Error> {
            Task { try await EnvelopeService.flushPendingWrappedKey(syncClient: client, syncRepo: sync) }
        }
        try sync.savePendingWrappedKey("left")
        let left = send()
        try #require(await waitUntil { SlowKeyServerProtocol.isHolding })
        try sync.beginAccount(userId: MadeUp.otherUserId)
        try sync.savePendingWrappedKey("next")
        let next = send()
        #expect(await waitUntil { SlowKeyServerProtocol.kept == ["next"] || sync.db.syncTurns.keysInLine == 2 })
        // Back in the first: there, the one that waits is still the older
        try sync.beginAccount(userId: userId)
        try sync.savePendingWrappedKey("back")
        let back = send()
        #expect(await waitUntil { sync.db.syncTurns.keysInLine >= 2 })
        #expect(SlowKeyServerProtocol.kept == ["next"])
        SlowKeyServerProtocol.letFirstLand()
        for sending in [left, next, back] { try await sending.value }
        #expect(SlowKeyServerProtocol.kept == ["next", "left", "back"])
    }

    /// The first one's key is on its way, or waits, when the second change comes.
    @Test(arguments: [true, false]) func aPasswordChangedTwiceSendsTheLastOne(isOnItsWay: Bool) async throws {
        let state = try await makeSyncedState()
        let masterKey = try #require(TestVaults.keyData(state))
        FakeKeyServerProtocol.reset()
        FakeKeyServerProtocol.failPuts = !isOnItsWay
        try await state.changePassword(currentPassword: notesPassword, newPassword: nextPassword)
        let first = state.keySending
        if !isOnItsWay { await first?.value }
        try await state.changePassword(currentPassword: nextPassword, newPassword: MadeUp.thirdPassword)
        FakeKeyServerProtocol.failPuts = false
        await first?.value
        await state.keySending?.value
        // The second's own try may have come before the server worked again
        #expect(try await runEnvelopeSetup(on: state, password: MadeUp.thirdPassword))
        #expect(try state.syncRepo?.getMetadata()?.pendingWrappedKey == nil)
        #expect(unwrap(try #require(FakeKeyServerProtocol.storedBlob), with: MadeUp.thirdPassword) == masterKey)
    }

    /// The app can be closed as soon as the vault has its new password. If nothing said then that the server
    /// still has the old one, the next unlock would take that for a change on another device.
    @Test func aNewPasswordIsStoredTogetherWithTheKeyThatTheServerStillNeeds() async throws {
        let state = try await makeSyncedState()
        let sync = try #require(state.syncRepo)
        let masterKey = try #require(TestVaults.keyData(state))
        FakeKeyServerProtocol.reset(blob: try wrap(masterKey, with: notesPassword))
        try sync.updateLastSync(at: "2026-05-01T10:00:00.000Z")
        try sync.markServerKeyOpened()
        // What is stored as the new password is, whatever comes after it
        try TestVaults.execute(state, """
            CREATE TRIGGER closed AFTER UPDATE OF pending_wrapped_key ON sync_metadata WHEN NEW.pending_wrapped_key IS NOT NULL
            BEGIN SELECT RAISE(ABORT, 'closed'); END
            """, [])
        await #expect(throws: (any Error).self) {
            try await state.changePassword(currentPassword: notesPassword, newPassword: nextPassword)
        }
        #expect(await state.verifyVaultPassword(notesPassword))
        try TestVaults.execute(state, "DROP TRIGGER closed", [])

        FakeKeyServerProtocol.failPuts = true
        try await state.changePassword(currentPassword: notesPassword, newPassword: nextPassword)
        let waiting = try #require(try sync.getMetadata()?.pendingWrappedKey)
        #expect(unwrap(waiting, with: nextPassword) == masterKey)
        await state.keySending?.value

        FakeKeyServerProtocol.failPuts = false
        #expect(try await runEnvelopeSetup(on: state, password: nextPassword))
        #expect(state.accountKeyNotice == nil)
        #expect(unwrap(try #require(FakeKeyServerProtocol.storedBlob), with: nextPassword) == masterKey)
    }

    enum AccountLeft: CaseIterable, Sendable { case onceChanged, whileWrapped, duringMerge }

    /// A key that waits would be sent to the account of then, over the one that its devices have.
    @Test(arguments: AccountLeft.allCases) func aKeyWrappedForOneAccountIsNotKeptForTheNext(left: AccountLeft) async throws {
        let isMerge = left == .duringMerge
        FakeKeyServerProtocol.reset(blob: isMerge ? try wrap(CryptoService.generateMasterKey(), with: notesPassword) : nil)
        let state = try await isMerge ? makeSyncedLegacyVault() : makeSyncedState()
        let sync = try #require(state.syncRepo)
        let next = MadeUp.otherUserId
        switch left {
        case .onceChanged:
            FakeKeyServerProtocol.beforeNextPut = { try? sync.beginAccount(userId: next) }
            try await state.changePassword(currentPassword: notesPassword, newPassword: nextPassword)
        case .whileWrapped:
            let key = try #require(TestVaults.keyData(state))
            let waiting = try #require(
                try await EnvelopeService.waitingKey(syncRepo: sync, newPassword: nextPassword, masterKeyData: key)
            )
            try sync.beginAccount(userId: next)
            try EnvelopeService.changePasswordLocal(
                encryptionRepo: #require(state.encryptionRepo), newPassword: nextPassword, masterKeyData: key, sending: waiting
            )
            #expect(await EnvelopeService.sendWaitingKey(syncRepo: sync, syncClient: makeClient(), over: waiting.connection))
        case .duringMerge:
            #expect(try await runEnvelopeSetup(on: state, password: notesPassword))
            try await state.changePassword(currentPassword: notesPassword, newPassword: nextPassword)
            state.willReKey = { try? sync.beginAccount(userId: next) }
            await state.mergeOntoAccountKey(try #require(state.pendingAccountKeyMerge))
        }
        await state.keySending?.value
        // The one that was on its way was for the account of then
        #expect(FakeKeyServerProtocol.putCount == (left == .onceChanged ? 1 : 0))
        let meta = try #require(try sync.getMetadata())
        #expect(meta.pendingWrappedKey == nil && !meta.serverKeyOpened && state.userErrorMessage == nil)
    }

    /// Unlocked with the old password, and it's only now that the server is asked.
    @Test(arguments: [true, false]) func aPasswordChangedBeforeTheServerIsAskedOpensTheNotes(isLegacy: Bool) async throws {
        FakeKeyServerProtocol.reset()
        let state = try await isLegacy ? makeSyncedLegacyVault() : makeSyncedState()
        let (vault, key) = (try #require(try state.encryptionRepo?.get()), try #require(state.keyManager.masterKey))
        state.settings.syncEnabled = false
        try await state.changePassword(currentPassword: notesPassword, newPassword: nextPassword)
        state.settings.syncEnabled = true

        #expect(await !EnvelopeService.tryEnvelopeSetup(appState: state, password: notesPassword, masterKey: key, vault: vault))
        #expect(FakeKeyServerProtocol.putCount == 0)
        #expect(await state.verifyVaultPassword(nextPassword))
    }

    /// The device was being connected while the password was changed.
    @Test(arguments: [true, false]) func theAccountsKeyIsNotSetUpWithAPasswordThatIsNoLongerTheVaults(isLegacy: Bool) async throws {
        FakeKeyServerProtocol.reset()
        let state = try await isLegacy ? makeSyncedLegacyVault() : makeSyncedState()
        state.settings.syncEnabled = false
        try await state.changePassword(currentPassword: notesPassword, newPassword: nextPassword)
        state.settings.syncEnabled = true
        #expect(await state.publishMissingAccountKey(password: notesPassword) == .wrongPassword)
        #expect(FakeKeyServerProtocol.putCount == 0)
    }

    @Test(arguments: Leaving.allCases) func faceIDUnlockDoesNotAskForAnAccountThatWasLeft(_ leaving: Leaving) async throws {
        let state = try await makeSyncedState()
        let sync = try #require(state.syncRepo)
        FakeKeyServerProtocol.reset()
        FakeKeyServerProtocol.beforeNextGet = { leaving.act(sync) }
        await state.checkAccountKeyAfterBiometricUnlock()
        #expect(!state.needsNotesPasswordForAccountKey)
    }

    /// An alert waits while a drawing is open, or another sheet.
    @Test(arguments: [true, false]) func aQuestionAboutTheKeyGoesWithTheAccount(disconnects: Bool) async throws {
        FakeKeyServerProtocol.reset(blob: try wrap(CryptoService.generateMasterKey(), with: notesPassword))
        let state = try await makeSyncedLegacyVault()
        #expect(try await runEnvelopeSetup(on: state, password: notesPassword))
        #expect(state.pendingAccountKeyMerge != nil)
        (state.needsNotesPasswordForAccountKey, state.accountKeyNotice) = (true, .passwordChangedElsewhere)

        if disconnects { state.disconnectSyncLocally() } else { try state.beginSyncAccount(userId: "another") }
        #expect(state.pendingAccountKeyMerge == nil && state.accountKeyNotice == nil && !state.needsNotesPasswordForAccountKey)
    }

    @Test func aLegacyVaultThatCannotBeReEncryptedIsLeftAsItWas() async throws {
        let accountKey = CryptoService.generateMasterKey()
        FakeKeyServerProtocol.reset(blob: try wrap(accountKey, with: notesPassword))
        let state = try await makeSyncedLegacyVault()
        let oldKeyData = try #require(TestVaults.keyData(state))
        _ = try state.createNote(content: "doomed", tags: [])
        let doomed = try #require(state.notes.first { $0.content == "doomed" })
        try TestVaults.execute(
            state, "UPDATE notes SET tags = ? WHERE id = ?", [try TestVaults.foreignCiphertext(), doomed.id]
        )
        let before = try TestVaults.snapshot(state)

        await state.mergeOntoAccountKey(PendingAccountKeyMerge(accountKey: accountKey, notesPassword: notesPassword))

        #expect(state.userErrorMessage == L.syncMergeFailedOnUnlock)
        #expect(TestVaults.keyData(state) == oldKeyData)
        #expect(try TestVaults.snapshot(state) == before)
        #expect(try state.encryptionRepo?.get()?.envelopeVersion == nil)
    }

    @Test func aLegacyVaultIsNotMigratedOntoItsOwnKeyWhenTheServerFails() async throws {
        FakeKeyServerProtocol.reset()
        FakeKeyServerProtocol.failGets = true
        let state = try await makeSyncedLegacyVault()
        let before = try TestVaults.snapshot(state)

        let ok = await EnvelopeService.tryEnvelopeSetup(
            appState: state, password: notesPassword, masterKey: try #require(state.keyManager.masterKey)
        )

        // A failed check used to count as "no key on the server", so the vault
        // was migrated onto its own key and diverged from the account's.
        #expect(!ok)
        #expect(try TestVaults.snapshot(state) == before)
        #expect(try state.encryptionRepo?.get()?.envelopeVersion == nil)
    }
}
