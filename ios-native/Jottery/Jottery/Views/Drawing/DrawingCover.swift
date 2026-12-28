import SwiftUI
import UIKit

extension View {
    /// Shows the open drawing over the whole screen until its session closes.
    func drawingCover() -> some View { modifier(DrawingCover()) }
}

/// SwiftUI presents one thing at a time from a view. It takes a cover away for an alert
/// that comes up, and never shows one that was asked for under a sheet. So a cover that
/// goes, or doesn't come, says nothing about the drawing: only the session ends it.
private struct DrawingCover: ViewModifier {
    @Environment(AppState.self) private var appState
    @State private var attempt = 0
    @State private var place = WindowReader.Place()

    /// A new one for each attempt, as SwiftUI presents an item only once.
    private struct Showing: Identifiable {
        let session: DrawingSession
        let attempt: Int
        var id: String { "\(session.token) \(attempt)" }
    }

    private static let interval = Duration.milliseconds(250)
    /// How often to look before giving up on a canvas that has never been on the screen,
    /// with something else in its place. Nothing can have been drawn on it.
    private static let patience = 8

    func body(content: Content) -> some View {
        content
            .background { WindowReader(place: place) }
            .fullScreenCover(item: Binding(
                get: { appState.openDrawing.map { Showing(session: $0, attempt: attempt) } },
                // Closing the session is what ends it, and that has been seen by `get`
                set: { _ in }
            )) { DrawingCanvasScreen(session: $0.session) }
            .task(id: appState.openDrawing?.token) {
                if let session = appState.openDrawing { await keepOnScreen(session) }
            }
    }

    private func keepOnScreen(_ session: DrawingSession) async {
        var looks = 0
        var hasBeenOnScreen = false
        while !session.isClosed {
            try? await Task.sleep(for: Self.interval)
            guard !Task.isCancelled, !session.isClosed else { return }
            if session.isOnScreen {
                hasBeenOnScreen = true
            } else if !place.isTaken {
                attempt += 1
            } else if !hasBeenOnScreen {
                looks += 1
                if looks == Self.patience { session.close() }
            }
        }
    }
}

/// Finds the window that a view is in.
private struct WindowReader: UIViewRepresentable {
    @MainActor
    final class Place {
        weak var view: UIView?
        /// Whether something covers the window's own content.
        var isTaken: Bool { view?.window?.rootViewController?.presentedViewController != nil }
    }

    let place: Place

    func makeUIView(context: Context) -> UIView {
        let view = UIView()
        view.isUserInteractionEnabled = false
        place.view = view
        return view
    }

    func updateUIView(_ view: UIView, context: Context) {}
}
