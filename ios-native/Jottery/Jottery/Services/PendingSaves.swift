import Foundation
import UIKit

/// Work that is saved only when asked, because saving it takes a while: a drawing,
/// which its page has to turn into a file first. Before the vault locks or the app
/// goes to the background, whoever holds such work gets to save it. The web's
/// `pendingSave.ts`.
@MainActor
final class PendingSaves {

    /// Takes a registration back.
    @MainActor
    final class Cancellation {
        private var onCancel: (() -> Void)?
        fileprivate init(_ onCancel: @escaping () -> Void) { self.onCancel = onCancel }

        func cancel() {
            onCancel?()
            onCancel = nil
        }
    }

    /// Waits out a limit. Tests replace it, to decide when that is.
    var pause: @Sendable (Duration) async -> Void
    private var registered: [(id: UUID, save: () async -> Bool)] = []

    init(pause: @escaping @Sendable (Duration) async -> Void = { try? await Task.sleep(for: $0) }) {
        self.pause = pause
    }

    var isEmpty: Bool { registered.isEmpty }

    /// `save` returns false if something couldn't be saved.
    func register(_ save: @escaping () async -> Bool) -> Cancellation {
        let id = UUID()
        registered.append((id, save))
        return Cancellation { [weak self] in self?.registered.removeAll { $0.id == id } }
    }

    /// Have everything saved, all at once. False if any of it couldn't be, or wasn't
    /// within the limit: then this returns, and the save is left to end by itself.
    func runAll(limit: Duration) async -> Bool {
        let saves = registered.map(\.save)
        guard !saves.isEmpty else { return true }
        return await within(limit) {
            let running = saves.map { save in Task { await save() } }
            var allSaved = true
            for save in running where await !save.value { allSaved = false }
            return allSaved
        }
    }

    /// What `work` returns, or false if it takes longer than the limit.
    func within(_ limit: Duration, _ work: @escaping () async -> Bool) async -> Bool {
        await withCheckedContinuation { continuation in
            var waiting: CheckedContinuation<Bool, Never>? = continuation
            var timer: Task<Void, Never>?
            func finish(_ result: Bool) {
                timer?.cancel()
                waiting?.resume(returning: result)
                waiting = nil
            }
            timer = Task { [pause] in
                await pause(limit)
                guard !Task.isCancelled else { return }
                finish(false)
            }
            Task { finish(await work()) }
        }
    }
}

/// Time to finish something after the app has left the screen, from iOS.
@MainActor
enum BackgroundTime {

    /// Hold on to it until the function this returns is called, or iOS wants it back.
    static func hold() -> @MainActor () -> Void { begin { $0() } }

    /// The same, but `isOver` is told when iOS wants it back. What it returns is then to be called within seconds, or iOS
    /// ends the app.
    static func hold(_ isOver: @escaping @MainActor () -> Void) -> @MainActor () -> Void { begin { _ in isOver() } }

    private static func begin(_ isOver: @escaping @MainActor (_ release: @MainActor () -> Void) -> Void) -> @MainActor () -> Void {
        var task = UIBackgroundTaskIdentifier.invalid
        func release() {
            guard task != .invalid else { return }
            UIApplication.shared.endBackgroundTask(task)
            task = .invalid
        }
        task = UIApplication.shared.beginBackgroundTask(withName: "Saving") {
            MainActor.assumeIsolated { isOver(release) }
        }
        return release
    }
}
