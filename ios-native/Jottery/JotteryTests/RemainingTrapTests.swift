import Foundation
import Testing

@testable import Jottery

/// Places where damaged input stopped the app instead of failing (ios-16).
@MainActor
struct RemainingTrapTests {

    // MARK: - Backup compression

    /// A backup batch that decrypts to nothing: an empty buffer has no base
    /// address, and the code force-unwrapped it.
    @Test func anEmptyBatchIsRefusedNotInflated() {
        #expect(throws: BackupError.decompressionFailed) {
            _ = try BackupService.decompress(Data())
        }
        #expect(throws: (any Error).self) {
            _ = try BackupService.inflate(Data())
        }
    }

    @Test func nothingToCompressIsRefused() {
        #expect(throws: BackupError.compressionFailed) {
            _ = try BackupService.compress(Data())
        }
    }

    @Test func whatIsCompressedComesBack() throws {
        let original = Data((0..<200_000).map { UInt8(truncatingIfNeeded: $0 / 7) })

        let packed = try BackupService.compress(original)

        #expect(packed.count < original.count)
        #expect(try BackupService.decompress(packed) == original)
    }

    /// A few bytes can claim to be gigabytes. The buffer used to double for as
    /// long as the stream kept going.
    @Test func aBatchThatInflatesPastTheLimitIsRefused() throws {
        let packed = try BackupService.compress(Data(count: 4_000_000))
        #expect(packed.count < 100_000)

        #expect(throws: BackupError.decompressionFailed) {
            _ = try BackupService.decompress(packed, limit: 1_000_000)
        }
        #expect(try BackupService.decompress(packed, limit: 8_000_000).count == 4_000_000)
    }

    @Test func theLimitIsFarAboveAnyRealBatch() {
        // An attachment batch is cut at 16 MB of blobs, plus the one that crossed it.
        #expect(BackupService.maxInflatedBytes >= 8 * (BackupService.attachmentBatchBytes + 2 * AttachmentLimits.maxBytes))
    }

    // MARK: - A damaged iteration count

    private func damagedVault(iterations: Int64) async throws -> AppState {
        let state = try await TestVaults.makeLegacyVault(password: "notes-password-correct-horse")
        state.lock()
        try TestVaults.execute(state, "UPDATE encryption_metadata SET iterations = ?", [iterations])
        return state
    }

    @Test(arguments: [Int64(-1), Int64(UInt32.max) + 1])
    func unlockingAVaultWithAnImpossibleIterationCountFails(iterations: Int64) async throws {
        let state = try await damagedVault(iterations: iterations)

        await #expect(throws: AppStateError.invalidSalt) {
            _ = try await state.unlock(password: "notes-password-correct-horse")
        }
        #expect(state.isLocked)
    }

    @Test func checkingAPasswordAgainstSuchAVaultSaysNo() async throws {
        let state = try await TestVaults.makeLegacyVault(password: "notes-password-correct-horse")
        try TestVaults.execute(state, "UPDATE encryption_metadata SET iterations = ?", [-1])

        #expect(await state.verifyVaultPassword("notes-password-correct-horse") == false)
    }

    @Test func changingThePasswordOfSuchAVaultFails() async throws {
        let state = try await TestVaults.makeLegacyVault(password: "notes-password-correct-horse")
        try TestVaults.execute(state, "UPDATE encryption_metadata SET iterations = ?", [-1])

        await #expect(throws: AppStateError.invalidSalt) {
            try await state.changePassword(
                currentPassword: "notes-password-correct-horse", newPassword: "another-notes-password-battery"
            )
        }
    }
}
