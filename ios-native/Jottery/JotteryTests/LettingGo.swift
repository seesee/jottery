import Foundation
import os
import Testing

/// Lets go of a test's devices once it's over. The hooks of a server often hold the device that holds
/// the server, and a process can have only so many vaults open.
struct LettingGo: SuiteTrait, TestTrait, TestScoping {
    final class Hooks: Sendable {
        private let clearing = OSAllocatedUnfairLock(initialState: [@Sendable () -> Void]())

        func atEnd(_ clear: @escaping @Sendable () -> Void) { clearing.withLock { $0.append(clear) } }
        func clear() { clearing.withLock { $0 }.forEach { $0() } }
    }

    @TaskLocal static var hooks: Hooks?

    /// All tests start at once, and with a few files to each vault that's more than a process may have
    /// open unless it asks for more.
    static let moreOpenFiles: Void = {
        var limit = rlimit()
        guard getrlimit(RLIMIT_NOFILE, &limit) == 0 else { return }
        limit.rlim_cur = min(limit.rlim_max, rlim_t(OPEN_MAX))
        setrlimit(RLIMIT_NOFILE, &limit)
    }()

    let isRecursive = true

    func provideScope(
        for test: Test, testCase: Test.Case?, performing function: @Sendable () async throws -> Void
    ) async throws {
        let hooks = Hooks()
        defer { hooks.clear() }
        try await Self.$hooks.withValue(hooks, operation: function)
    }
}

extension Trait where Self == LettingGo {
    static var lettingGo: Self { Self() }
}
