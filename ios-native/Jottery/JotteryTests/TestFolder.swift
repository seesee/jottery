import Foundation
import os

@testable import Jottery

/// The folder of a vault, which is deleted once nothing holds its database any more. So many are made
/// that they would fill the disk.
final class TestFolder: Sendable {
    nonisolated(unsafe) private static let key = UnsafeRawPointer(UnsafeMutablePointer<UInt8>.allocate(capacity: 1))
    private let url: URL

    /// Those whose database something still holds. They go as the run ends.
    private static let left: OSAllocatedUnfairLock<Set<URL>> = {
        atexit { TestFolder.left.withLock { $0 }.forEach { try? FileManager.default.removeItem(at: $0) } }
        return OSAllocatedUnfairLock(initialState: [])
    }()

    private init(url: URL) {
        self.url = url
        Self.left.withLock { _ = $0.insert(url) }
    }

    deinit {
        try? FileManager.default.removeItem(at: url)
        Self.left.withLock { _ = $0.remove(url) }
    }

    /// A database in `folder`, which the test has just made for it.
    static func database(in folder: URL) throws -> DatabaseManager {
        let db = try DatabaseManager(path: folder.appendingPathComponent("test.db").path)
        objc_setAssociatedObject(db, key, TestFolder(url: folder), .OBJC_ASSOCIATION_RETAIN)
        return db
    }
}
