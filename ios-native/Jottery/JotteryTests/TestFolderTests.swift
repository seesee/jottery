import Foundation
import Testing

@testable import Jottery

/// A run of all tests makes thousands of vaults. The simulator keeps its temporary folder.
@MainActor
struct TestFolderTests {
    @Test func aVaultIsDeletedOnceItsTestIsOver() async throws {
        let folder: URL
        do {
            let state = try TestVaults.makeState()
            try await state.createVault(password: "notes-password-correct-horse")
            _ = try state.createNote(content: "text", tags: [])
            folder = URL(fileURLWithPath: try #require(state.db).dbPool.path).deletingLastPathComponent()
            #expect(FileManager.default.fileExists(atPath: folder.path))
        }
        #expect(await waitUntil { !FileManager.default.fileExists(atPath: folder.path) })
    }

    @Test func aFolderFromBeforeStays() throws {
        let earlier = FileManager.default.temporaryDirectory
            .appendingPathComponent("jottery-test-vault-\(UUID().uuidString)", isDirectory: true)
        try FileManager.default.createDirectory(at: earlier, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: earlier) }
        _ = try TestVaults.makeState()
        #expect(FileManager.default.fileExists(atPath: earlier.path))
    }
}
