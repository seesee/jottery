import Foundation

/// Where a picture of an old version is.
enum VersionPictureState: Equatable, Sendable {
    case here, fetching
    /// Not signed in to sync, or no usable answer from the server.
    case unreachable
    case notOnServer
}

/// Fetches the pictures of the versions looked at, for as long as the browser is open:
/// each file is asked for once, whichever versions have it.
@MainActor
final class VersionPictures {

    /// Replaced by tests.
    var fetch: @MainActor (AppState, AttachmentRef) async -> VersionPictureState = { await $0.fetchVersionPicture($1) }

    /// Lets the view appear first. SwiftUI can start a view's task before that, and loses
    /// what it writes to the view's state unless it has waited for something. Replaced by
    /// tests, to see a version before its files have been looked for.
    var willLook: @MainActor () async -> Void = { await Task.yield() }

    private var asked: [String: Task<VersionPictureState, Never>] = [:]

    /// Says of each of these files whether it's here, and fetches those that aren't, one
    /// at a time. Says nothing more once its task is cancelled or the vault has locked. A
    /// file that is on its way then still arrives, and is stored.
    func find(
        _ refs: [AttachmentRef], in appState: AppState,
        onChange: (AttachmentRef, VersionPictureState) -> Void
    ) async {
        await willLook()
        guard !Task.isCancelled, !appState.isLocked else { return }
        let held = appState.heldFiles(among: refs.map(\.data))
        for ref in refs { onChange(ref, held.contains(ref.data) ? .here : .fetching) }
        for ref in refs where !held.contains(ref.data) {
            let state = await ask(for: ref, in: appState)
            guard !Task.isCancelled, !appState.isLocked else { return }
            onChange(ref, state)
        }
    }

    private func ask(for ref: AttachmentRef, in appState: AppState) async -> VersionPictureState {
        if let answer = asked[ref.data] { return await answer.value }
        let answer = Task { await fetch(appState, ref) }
        asked[ref.data] = answer
        return await answer.value
    }
}
