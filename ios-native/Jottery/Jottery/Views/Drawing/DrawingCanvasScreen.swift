import SwiftUI

/// The canvas over the whole screen, with what the page can't say itself: that it's
/// saving, that it couldn't, and what Cancel would lose.
struct DrawingCanvasScreen: View {
    @Environment(AppState.self) private var appState
    @Bindable var session: DrawingSession

    /// A lock waits for the drawing, too.
    private var isBusy: Bool { session.isSaving || appState.isLocking }

    var body: some View {
        ZStack {
            VStack(spacing: 0) {
                if let pages = session.pages { DrawingPageBar(session: session, pages: pages) }
                DrawingCanvasView(session: session)
                    .ignoresSafeArea(edges: session.pages == nil ? .all : [.horizontal, .bottom])
            }
            .disabled(isBusy)
            .accessibilityHidden(isBusy)

            if !session.isOpen {
                opening
            } else if isBusy {
                saving
            }

            VStack {
                Spacer()
                if let message = session.errorMessage {
                    errorBanner(message)
                }
            }
        }
        .overlay { ToastView() }
        // The list of pages below may not hear of a sync, nor the canvas of a file that comes
        // after its note
        .onChange(of: session.pages.flatMap { appState.displayedNote(id: $0.noteId) }) { _, note in
            if let note { session.pages?.follow(note) }
        }
        .onChange(of: appState.lastSyncAt) { _, _ in session.pages?.refresh() }
        // The edges of the screen are for drawing first
        .defersSystemGestures(on: .all)
        // Not a confirmation dialog, which leaves out the way back to the canvas
        .alert(title, isPresented: isAsking, presenting: session.question) { question in
            Button(confirm(question), role: .destructive) { session.leaveAsItWas() }
            if question != .discard {
                Button(L.inkKeepSaved) { session.keepSaved() }
            }
            Button(L.inkKeepDrawing, role: .cancel) {}
        } message: { question in
            Text(message(question))
        }
    }

    // MARK: - Over the canvas

    /// Cancel is on the page, which isn't there yet, and might never be.
    private var opening: some View {
        VStack(spacing: 20) {
            ProgressView()
            Button(L.inkCancel) { session.cancel() }
        }
        .frame(maxWidth: .infinity, maxHeight: .infinity)
        .background(Color(.systemBackground).ignoresSafeArea())
    }

    private var saving: some View {
        ZStack {
            Color.black.opacity(0.2).ignoresSafeArea()
            ProgressView(L.inkSaving)
                .padding(20)
                .background(.regularMaterial, in: RoundedRectangle(cornerRadius: 12))
        }
        .accessibilityAddTraits(.isModal)
    }

    private func errorBanner(_ message: String) -> some View {
        HStack(spacing: 8) {
            Image(systemName: "exclamationmark.triangle.fill")
                .foregroundStyle(.red)
                .accessibilityHidden(true)
            Text(message)
                .font(.subheadline)
                .frame(maxWidth: .infinity, alignment: .leading)
            Button {
                session.errorMessage = nil
            } label: {
                Image(systemName: "xmark")
                    .frame(width: 44, height: 44)
                    .contentShape(Rectangle())
            }
            .accessibilityLabel(L.inkClose)
        }
        .padding(.leading, 16)
        .padding(.vertical, 8)
        .background(.regularMaterial, in: RoundedRectangle(cornerRadius: 12))
        .padding()
        .onAppear { UIAccessibility.post(notification: .announcement, argument: message) }
    }

    // MARK: - The question

    private var isAsking: Binding<Bool> {
        Binding(get: { session.question != nil }, set: { if !$0 { session.question = nil } })
    }

    private var title: String {
        switch session.question {
        case .remove: L.inkRemoveTitle
        case .restore: L.inkRestoreTitle
        case .discard, nil: L.inkDiscardTitle
        }
    }

    private func message(_ question: DrawingSession.CancelQuestion) -> String {
        switch question {
        case .discard: L.inkDiscardMessage
        case .remove: L.inkRemoveMessage
        case .restore: L.inkRestoreMessage
        }
    }

    private func confirm(_ question: DrawingSession.CancelQuestion) -> String {
        switch question {
        case .discard: L.inkDiscardConfirm
        case .remove: L.inkRemoveConfirm
        case .restore: L.inkRestoreConfirm
        }
    }
}
