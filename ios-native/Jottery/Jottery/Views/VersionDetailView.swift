import SwiftUI

/// An old version of a note, to look at and restore. It reads its content from the
/// record it's given, and shares none of it with the list it was opened from.
struct VersionDetailView: View {
    @Environment(AppState.self) private var appState
    @Environment(\.dismiss) private var dismiss
    let version: NoteVersionRecord
    /// The one listed next below it, if any.
    let before: NoteVersionRecord?
    let pictures: VersionPictures
    @Binding var isRestoring: Bool
    let onRestore: () -> Void

    private enum Form { case preview, text }

    /// What was read from the version. Let go of at a lock.
    private struct Opened {
        /// Nil if it can't be decrypted.
        let content: String?
        /// Of a Drawing version.
        var pages: VersionPages?
        /// With their names in the clear.
        var attachments: [AttachmentRef] = []

        var isEmpty: Bool { content?.allSatisfy(\.isWhitespace) == true }
    }

    @State private var form = Form.preview
    @State private var opened: Opened?

    var body: some View {
        NavigationStack {
            VStack(spacing: 0) {
                if let opened {
                    if hasPreview(opened) {
                        Picker(L.versionShowAs, selection: $form) {
                            Text(L.versionPreview).tag(Form.preview)
                            Text(L.versionText).tag(Form.text)
                        }
                        .pickerStyle(.segmented)
                        .padding(.horizontal)
                        .padding(.vertical, 8)
                    }
                    shown(opened)
                        .frame(maxWidth: .infinity, maxHeight: .infinity)
                }
            }
            .frame(maxWidth: .infinity, maxHeight: .infinity)
            .navigationTitle(version.historyTitle)
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .cancellationAction) {
                    Button(L.versionHistoryDone) { dismiss() }
                }
                ToolbarItem(placement: .confirmationAction) {
                    Button(L.versionHistoryRestore) {
                        onRestore()
                    }
                    .bold()
                    .disabled(isRestoring)
                }
            }
        }
        // This covers the list's own
        .overlay { ToastView() }
        .onAppear { if opened == nil { open() } }
        .onChange(of: appState.isLocked) { _, isLocked in
            if isLocked { opened = nil } else { open() }
        }
    }

    private var isDrawing: Bool { version.syntaxLanguage == NoteType.drawing }

    private func hasPreview(_ opened: Opened) -> Bool {
        opened.content != nil && (isDrawing || version.syntaxLanguage == "markdown")
    }

    @ViewBuilder
    private func shown(_ opened: Opened) -> some View {
        if form == .preview, let pages = opened.pages {
            VersionPagesView(version: pages, attachments: opened.attachments, pictures: pictures, isRestoring: isRestoring)
        } else if opened.isEmpty {
            // Or it would look like one that failed to open
            Text(L.versionEmpty).foregroundStyle(.secondary).padding()
        } else if form == .preview, hasPreview(opened), let content = opened.content {
            VersionMarkdownView(content: content, attachments: opened.attachments, pictures: pictures)
        } else {
            ScrollView {
                // Selectable, as copying is the only way to get the text back from
                // a version whose attachment can't be had: it can't be restored.
                Text(opened.content ?? L.versionHistoryCouldntDecrypt)
                    .font(.system(.body, design: .monospaced))
                    .textSelection(.enabled)
                    .frame(maxWidth: .infinity, alignment: .leading)
                    .padding()
            }
        }
    }

    // MARK: - Reading it

    private func open() {
        guard let content = text(of: version) else {
            opened = Opened(content: nil)
            return
        }
        opened = Opened(
            content: content,
            // If the one before can't be read, nobody can say what changed
            pages: isDrawing ? VersionPages(text: content, before: before.flatMap(text(of:))) : nil,
            attachments: attachments()
        )
    }

    private func text(of version: NoteVersionRecord) -> String? {
        guard let key = appState.keyManager.masterKey else { return nil }
        return try? CryptoService.decryptText(CryptoService.parseEncryptedJSON(version.content), key: key)
    }

    private func attachments() -> [AttachmentRef] {
        guard let key = appState.keyManager.masterKey,
              let refs = try? JSONDecoder().decode([AttachmentRef].self, from: Data(version.attachments.utf8)) else {
            return []
        }
        return refs.map { ref in
            var shown = ref
            shown.filename = AttachmentFilename.display(stored: ref.filename, key: key)
            return shown
        }
    }
}
