import SwiftUI
import UIKit

/// The note list beside the open note, for a screen wide enough for both:
/// iPhone Duo's inner display and iPad.
///
/// The system's split view isn't used here. On iPhone Duo it shows the list as a
/// drawer over the note and hides it as soon as a note is picked, which the app
/// can't prevent. Here the list stays until the user hides it, and takes a set
/// share of the width (`PaneLayout`).
struct TwoPaneView: View {
    @Environment(AppState.self) private var appState
    /// Remembered on this device: a note given the whole screen stays that way.
    @AppStorage("listPaneHidden") private var listHidden = false

    var body: some View {
        GeometryReader { proxy in
            HStack(spacing: 0) {
                if !listHidden {
                    NavigationStack {
                        NoteListView(showsTagsInList: true, hideList: { setListHidden(true) })
                    }
                    .frame(width: PaneLayout.listWidth(
                        containerWidth: proxy.size.width,
                        activeFold: FoldLayout.activeVerticalFold(in: proxy)
                    ))
                    .transition(.move(edge: .leading))

                    Divider().ignoresSafeArea()
                }

                NavigationStack {
                    NoteDetailView()
                        .toolbar {
                            // With the list showing, its own bar holds the button that hides it.
                            NoteBarItems(showList: listHidden ? { setListHidden(false) } : nil, showsSteps: true)
                        }
                }
            }
        }
        // Search, and anything else that needs the list, brings it back.
        .onChange(of: appState.listRevealRequests) { _, _ in
            setListHidden(false)
        }
    }

    private func setListHidden(_ hidden: Bool) {
        withAnimation(.snappy) { listHidden = hidden }
    }
}

/// What the note pane shows: the open note, its conflict, or that there's none.
struct NoteDetailView: View {
    @Environment(AppState.self) private var appState

    var body: some View {
        if let noteId = appState.selectedNoteId,
           let conflict = appState.pendingConflicts.first(where: { $0.id == noteId }) {
            ConflictDetailView(conflict: conflict)
        } else if let noteId = appState.selectedNoteId, let note = appState.displayedNote(id: noteId) {
            NoteEditorView(note: note)
        } else {
            ContentUnavailableView(
                L.editorNoNoteSelected,
                systemImage: "doc.text",
                description: Text(L.editorNoNoteSelectedDescription)
            )
        }
    }
}

/// The tasks that are always in the bar beside a note: a new note, and the
/// previous and next ones in the list. iPhone Duo puts its bar down the side of
/// the screen, and these are ordinary toolbar items, so they go there with it.
struct NoteBarItems: ToolbarContent {
    @Environment(AppState.self) private var appState
    /// Brings the list back, when it's hidden. Nil when there's nothing to bring back.
    let showList: (() -> Void)?
    /// False where the bar has no room for them. They're in the note's menu instead.
    let showsSteps: Bool

    var body: some ToolbarContent {
        ToolbarItemGroup(placement: .primaryAction) {
            if let showList {
                Button(action: showList) {
                    Label(L.noteListShowList, systemImage: "sidebar.leading")
                }
            }

            Button {
                appState.createNoteFromBar()
            } label: {
                Label(L.noteListNewNote, systemImage: "square.and.pencil")
            }
            .disabled(appState.isSelectingNotes)

            if showsSteps {
                NoteStepButtons()
            }
        }
    }
}

/// Previous and next, for the bar or the note's menu.
struct NoteStepButtons: View {
    @Environment(AppState.self) private var appState

    var body: some View {
        Button {
            appState.openAdjacentNote(-1)
        } label: {
            Label(L.editorPreviousNote, systemImage: "chevron.up")
        }
        .disabled(appState.adjacentNoteId(-1) == nil)

        Button {
            appState.openAdjacentNote(1)
        } label: {
            Label(L.editorNextNote, systemImage: "chevron.down")
        }
        .disabled(appState.adjacentNoteId(1) == nil)
    }
}

extension EnvironmentValues {
    /// Whether previous and next go in the note's menu, for want of room in the bar.
    @Entry var noteStepsInMenu = false
}

/// Tells whether the system has put its bar down the side of the screen, as
/// iPhone Duo does. A bar there has room for more than one along the top of a
/// phone. SwiftUI has no environment value for it, so this asks UIKit.
struct VerticalBarReader: UIViewRepresentable {
    @Binding var hasVerticalBar: Bool

    func makeUIView(context: Context) -> TraitView {
        let view = TraitView()
        view.isUserInteractionEnabled = false
        view.onChange = { [binding = $hasVerticalBar] has in
            if binding.wrappedValue != has { binding.wrappedValue = has }
        }
        return view
    }

    func updateUIView(_ view: TraitView, context: Context) {}

    final class TraitView: UIView {
        var onChange: ((Bool) -> Void)?

        override init(frame: CGRect) {
            super.init(frame: frame)
            if #available(iOS 27.1, *) {
                registerForTraitChanges(UITraitCollection.systemTraitsAffectingVerticalBarEdge) { (view: TraitView, _) in
                    view.report()
                }
            }
        }

        @available(*, unavailable)
        required init?(coder: NSCoder) { fatalError("Not used") }

        override func didMoveToWindow() {
            super.didMoveToWindow()
            report()
        }

        private func report() {
            var has = false
            if #available(iOS 27.1, *) {
                has = traitCollection.verticalBarEdge != .unspecified
            }
            // Not during a view update.
            DispatchQueue.main.async { [weak self] in self?.onChange?(has) }
        }
    }
}
