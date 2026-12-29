import SwiftUI

/// An old version of a note, to look at and restore. It reads its content from the
/// record it's given, and shares none of it with the list it was opened from.
struct VersionDetailView: View {
    @Environment(AppState.self) private var appState
    @Environment(\.dismiss) private var dismiss
    let version: NoteVersionRecord
    @Binding var isRestoring: Bool
    let onRestore: () -> Void

    @State private var content = ""

    var body: some View {
        NavigationStack {
            ScrollView {
                // Selectable, as copying is the only way to get the text back from
                // a version whose attachment can't be had: it can't be restored.
                Text(content)
                    .font(.system(.body, design: .monospaced))
                    .textSelection(.enabled)
                    .frame(maxWidth: .infinity, alignment: .leading)
                    .padding()
            }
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
        .onAppear { content = text(of: version) ?? L.versionHistoryCouldntDecrypt }
    }

    private func text(of version: NoteVersionRecord) -> String? {
        guard let key = appState.keyManager.masterKey else { return nil }
        return try? CryptoService.decryptText(CryptoService.parseEncryptedJSON(version.content), key: key)
    }
}
