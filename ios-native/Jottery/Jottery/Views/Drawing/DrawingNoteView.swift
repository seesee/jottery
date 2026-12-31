import QuickLook
import SwiftUI

/// A Drawing note: its name and its pages, in place of a text editor. It shows what
/// `DrawingPages` has, and a page that is tapped opens on the canvas.
struct DrawingNoteView: View {
    @Environment(AppState.self) private var appState
    let note: DecryptedNote
    let pages: DrawingPages

    @FocusState private var isNaming: Bool
    @State private var renaming: String?
    @State private var newName = ""
    @State private var deleting: String?
    @State private var previewURL: URL?

    var body: some View {
        ScrollView {
            VStack(alignment: .leading, spacing: 16) {
                name
                if pages.hasOtherText {
                    Label(pages.isReadOnly ? L.drawingOtherTextReadOnly : L.drawingOtherText, systemImage: "text.alignleft")
                        .font(.footnote)
                        .foregroundStyle(.secondary)
                }
                grid
            }
            .padding()
        }
        .scrollDismissesKeyboard(.interactively)
        .onAppear { pages.refresh() }
        .onChange(of: note) { _, changed in pages.follow(changed) }
        // A page's file may come after the note
        .onChange(of: appState.lastSyncAt) { _, _ in pages.refresh() }
        .onChange(of: isNaming) { _, isNaming in
            if !isNaming { pages.saveName() }
        }
        // The field goes, with what is typed in it
        .onChange(of: pages.isReadOnly) { _, isReadOnly in
            if isReadOnly { pages.saveName() }
        }
        .onDisappear { pages.saveName() }
        .alert(L.drawingRenamePage, isPresented: isShowing($renaming), presenting: renaming) { id in
            TextField(L.drawingName, text: $newName)
            Button(L.commonCancel, role: .cancel) {}
            Button(L.drawingRenamePage) {
                guard saveName() else { return }
                pages.typeName(newName, forPage: id)
                pages.saveName()
            }
        }
        .alert(L.drawingDeletePageTitle, isPresented: isShowing($deleting), presenting: deleting) { id in
            Button(L.drawingDeletePage, role: .destructive) {
                change(id) { try pages.removePage(at: $0) }
            }
            Button(L.commonCancel, role: .cancel) {}
        } message: { _ in
            Text(L.drawingDeletePageMessage)
        }
        .quickLookPreview($previewURL)
        .onChange(of: previewURL) { closed, _ in
            if let closed { appState.temporaryFiles.remove(closed) }
        }
    }

    // MARK: - The name

    /// The first page's, which is the note's title.
    @ViewBuilder
    private var name: some View {
        if let first = pages.pages.first {
            if pages.isReadOnly {
                if !first.label.isEmpty { Text(first.label).font(.title2.bold()) }
            } else {
                TextField(L.drawingName, text: Binding(
                    get: { pages.name(ofPage: first.id) },
                    // Also set as the field loses the focus, with what it already had
                    set: { if $0 != pages.name(ofPage: first.id) { pages.typeName($0, forPage: first.id) } }
                ))
                .font(.title2.bold())
                .focused($isNaming)
                .submitLabel(.done)
                .onSubmit { pages.saveName() }
            }
        }
    }

    // MARK: - The pages

    /// A page that isn't there yet is nothing to look at.
    private var shown: [DrawingPages.Page] {
        pages.isReadOnly ? pages.pages.filter { !$0.isNew } : pages.pages
    }

    private var grid: some View {
        LazyVGrid(columns: [GridItem(.adaptive(minimum: 140, maximum: 260), spacing: 16)], spacing: 16) {
            ForEach(Array(shown.enumerated()), id: \.element.id) { index, page in
                button(page, number: index + 1)
            }
            if !pages.isReadOnly { addButton }
        }
        .overlay {
            if shown.isEmpty { Text(L.drawingNoPages).foregroundStyle(.secondary).padding(.top, 48) }
        }
    }

    private func button(_ page: DrawingPages.Page, number: Int) -> some View {
        let label = pages.name(ofPage: page.id)
        let place = L.drawingPageOf(number, shown.count)
        return Button {
            open(page)
        } label: {
            VStack(spacing: 6) {
                DrawingPageThumbnail(attachment: pages.attachment(of: page), status: page.status, pages: pages)
                Text(label.isEmpty ? L.drawingPageLabel(number) : label)
                    .font(.subheadline)
                    .lineLimit(1)
                    .foregroundStyle(.primary)
            }
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .accessibilityLabel(label.isEmpty ? place : "\(place), \(label)")
        .accessibilityValue(page.status.message ?? "")
        .contextMenu { if !pages.isReadOnly { menu(page) } }
    }

    private var addButton: some View {
        Button {
            guard saveName() else { return }
            let index = pages.addPage()
            open(pages.pages[index])
        } label: {
            VStack(spacing: 6) {
                RoundedRectangle(cornerRadius: 6)
                    .strokeBorder(.secondary, style: StrokeStyle(lineWidth: 1, dash: [6, 4]))
                    .aspectRatio(DrawingPageThumbnail.aspectRatio, contentMode: .fit)
                    .overlay { Image(systemName: "plus").font(.title) }
                Text(L.drawingAddPage).font(.subheadline).lineLimit(1)
            }
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .foregroundStyle(.accent)
        .accessibilityLabel(L.drawingAddPage)
    }

    @ViewBuilder
    private func menu(_ page: DrawingPages.Page) -> some View {
        let index = pages.index(of: page.id) ?? 0
        Button {
            guard saveName() else { return }
            newName = pages.name(ofPage: page.id)
            renaming = page.id
        } label: {
            Label(L.drawingRenamePage, systemImage: "pencil")
        }
        if index > 0 {
            Button {
                change(page.id) { try pages.movePage(from: $0, to: $0 - 1) }
            } label: {
                Label(L.drawingMovePageUp, systemImage: "arrow.up")
            }
        }
        if index < pages.pages.count - 1 {
            Button {
                change(page.id) { try pages.movePage(from: $0, to: $0 + 1) }
            } label: {
                Label(L.drawingMovePageDown, systemImage: "arrow.down")
            }
        }
        if !page.isNew || pages.pages.count > 1 {
            Divider()
            Button(role: .destructive) {
                deleting = page.id
            } label: {
                Label(L.drawingDeletePage, systemImage: "trash")
            }
        }
    }

    // MARK: - Doing it

    private func saveName() -> Bool {
        isNaming = false
        return pages.saveName()
    }

    /// Change a page, wherever it is by now.
    private func change(_ id: String, _ make: (_ index: Int) throws -> Void) {
        guard saveName(), let index = pages.index(of: id) else { return }
        do {
            try withAnimation { try make(index) }
        } catch {
            Log.debug("[Drawing] page not changed: \(error)")
            appState.reportError(L.errorCouldntSaveNote)
        }
    }

    /// On the canvas, or as a picture if it can't be drawn on.
    private func open(_ page: DrawingPages.Page) {
        guard saveName() else { return }
        let isPicture = pages.isReadOnly || !page.canBeDrawnOn
        Task {
            if isPicture, page.status != .missing, let ref = pages.attachment(of: page) {
                await preview(ref)
            } else {
                await appState.draw(on: page.id, of: pages)
            }
        }
    }

    private func preview(_ ref: AttachmentRef) async {
        switch await appState.readDrawing(ref) {
        case .success(let bytes):
            // It may have been locked meanwhile
            guard !appState.isLocked else { return }
            do {
                previewURL = try appState.temporaryFiles.write(bytes, named: ref.filename)
            } catch {
                appState.reportError(L.attachmentsDecryptFailed)
            }
        case .failure(let problem): appState.reportError(problem.message)
        }
    }

    private func isShowing(_ id: Binding<String?>) -> Binding<Bool> {
        Binding(get: { id.wrappedValue != nil }, set: { if !$0 { id.wrappedValue = nil } })
    }
}
