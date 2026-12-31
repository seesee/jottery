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
