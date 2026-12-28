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
    /// One for each way of holding the screen, as the room for a list differs.
    @AppStorage("listPaneHidden.wide") private var hiddenWhenWide = false
    @AppStorage("listPaneHidden.tall") private var hiddenWhenTall = false

    /// The widths the divider was dragged to, one for each way of holding the
    /// screen (`PaneLayout.widthKey`). Zero until it has been.
    @AppStorage("listPaneWidth.wide") private var wideWidth = 0.0
    @AppStorage("listPaneWidth.tall") private var tallWidth = 0.0
    /// Where a drag in progress has the divider.
    @State private var draggedWidth: CGFloat?
    @State private var widthAtDragStart: CGFloat?
    /// Goes back to false however a drag ends, including when the system takes
    /// it away (the hinge moving, a rotation), which never reaches `onEnded`.
    @GestureState private var isDraggingDivider = false

    var body: some View {
        GeometryReader { proxy in
            let fold = FoldLayout.activeVerticalFold(in: proxy)
            let whole = PaneLayout.wholeSize(proxy.size, safeArea: proxy.safeAreaInsets)
            let wide = PaneLayout.isWide(whole)
            let listHidden = wide ? hiddenWhenWide : hiddenWhenTall
            let listWidth = PaneLayout.listWidth(
                containerWidth: proxy.size.width,
                activeFold: fold,
                preferred: draggedWidth ?? (wide ? wideWidth : tallWidth).nonZero
            )

            HStack(spacing: 0) {
                if !listHidden {
                    NavigationStack {
                        NoteListView(showsTagsInList: true, hideList: { setListHidden(true, wide: wide) })
                    }
                    .frame(width: listWidth)
                    .transition(.move(edge: .leading))

                    PaneDivider()
                        // Partly folded, the divider belongs on the fold.
                        .gesture(fold == nil ? resize(from: listWidth, containerWidth: proxy.size.width, wide: wide) : nil)
                }

                NavigationStack {
                    NoteDetailView()
                        .toolbar {
                            // With the list showing, its own bar holds the button that hides it.
                            if listHidden {
                                ToolbarItem(placement: .primaryAction) {
                                    Button { setListHidden(false, wide: wide) } label: {
                                        Label(L.noteListShowList, systemImage: "sidebar.leading")
                                    }
                                }
                            }
                        }
                }
            }
            // Search, and anything else that needs the list, brings it back.
            .onChange(of: appState.listRevealRequests) { _, _ in
                setListHidden(false, wide: wide)
            }
            .onChange(of: isDraggingDivider) { _, dragging in
                // A drag that was cancelled leaves nothing behind.
                if !dragging {
                    draggedWidth = nil
                    widthAtDragStart = nil
                }
            }
        }
    }

    private func resize(from current: CGFloat, containerWidth: CGFloat, wide: Bool) -> some Gesture {
        DragGesture(minimumDistance: 2, coordinateSpace: .global)
            .updating($isDraggingDivider) { _, dragging, _ in dragging = true }
            .onChanged { drag in
                let start = widthAtDragStart ?? current
                widthAtDragStart = start
                draggedWidth = PaneLayout.listWidth(
                    containerWidth: containerWidth, activeFold: nil, preferred: start + drag.translation.width
                )
            }
            .onEnded { _ in
                if let draggedWidth {
                    // Back at the usual width, nothing is remembered, so it goes
                    // on following the size of the screen.
                    let usual = PaneLayout.listWidth(containerWidth: containerWidth, activeFold: nil)
                    let kept = draggedWidth > usual ? Double(draggedWidth) : 0
                    if wide { wideWidth = kept } else { tallWidth = kept }
                }
                draggedWidth = nil
                widthAtDragStart = nil
            }
    }

    private func setListHidden(_ hidden: Bool, wide: Bool) {
        // Select mode has nowhere to show without the list.
        if hidden { appState.endSelectingNotes() }
        withAnimation(.snappy) {
            if wide { hiddenWhenWide = hidden } else { hiddenWhenTall = hidden }
        }
    }
}

/// The line between the panes, with room either side of it for a finger to take
/// hold and drag.
private struct PaneDivider: View {
    var body: some View {
        Divider()
            .ignoresSafeArea()
            .overlay {
                // Mostly over the list's edge, to leave the note's first characters
                // and the start of its lines to the editor.
                Color.clear
                    .frame(width: 24)
                    .contentShape(Rectangle())
                    .offset(x: -8)
                    .ignoresSafeArea()
            }
            .zIndex(1)
            .accessibilityHidden(true)
    }
}

/// What the note pane shows: the open note, its conflict, or that there's none.
struct NoteDetailView: View {
    @Environment(AppState.self) private var appState

    var body: some View {
        if let noteId = appState.selectedNoteId,
           let conflict = appState.pendingConflicts.first(where: { $0.id == noteId }) {
            // It has no menu of its own for previous and next to go in.
            ConflictDetailView(conflict: conflict)
                .toolbar { NoteBarItems(alwaysShowsSteps: true) }
        } else if let noteId = appState.selectedNoteId, let note = appState.displayedNote(id: noteId) {
            // The editor places them itself, either side of its own menu.
            NoteEditorView(note: note)
        } else {
            ContentUnavailableView(
                L.editorNoNoteSelected,
                systemImage: "doc.text",
                description: Text(L.editorNoNoteSelectedDescription)
            )
            .toolbar { NoteBarItems() }
        }
    }
}

/// The tasks that are always in the bar beside a note: a new note, and the
/// previous and next ones in the list. iPhone Duo puts its bar down the side of
/// the screen, and these are ordinary toolbar items, so they go there with it.
struct NoteBarItems: ToolbarContent {
    @Environment(AppState.self) private var appState
    /// True where the bar has no room for previous and next. They're in the note's menu.
    @Environment(\.noteStepsInMenu) private var stepsInMenu
    /// For a screen with no menu to hold them.
    var alwaysShowsSteps = false

    var body: some ToolbarContent {
        ToolbarItemGroup(placement: .primaryAction) {
            NewNoteButton()
                .disabled(appState.isSelectingNotes)

            if alwaysShowsSteps || !stepsInMenu {
                NoteStepButtons()
            }
        }
    }
}

/// A tap makes a note, and holding it offers a drawing as well.
struct NewNoteButton: View {
    @Environment(AppState.self) private var appState

    var body: some View {
        Menu {
            Button {
                appState.createNoteFromBar()
            } label: {
                Label(L.noteListNewNote, systemImage: "square.and.pencil")
            }
            Button {
                appState.createDrawingFromBar()
            } label: {
                Label(L.drawingNew, systemImage: "scribble.variable")
            }
        } label: {
            Label(L.noteListNewNote, systemImage: "square.and.pencil")
        } primaryAction: {
            appState.createNoteFromBar()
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
    /// Whether the system's bar runs down the side of the screen, as on iPhone Duo.
    /// The note's menu then leads it, at the top, not trails it.
    @Entry var hasVerticalBar = false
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

private extension Double {
    /// Nil for the zero that stands for "never set".
    var nonZero: CGFloat? { self > 0 ? CGFloat(self) : nil }
}
