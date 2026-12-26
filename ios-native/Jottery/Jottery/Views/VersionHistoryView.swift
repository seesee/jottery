import SwiftUI

struct VersionHistoryView: View {
    @Environment(AppState.self) private var appState
    @Environment(\.dismiss) private var dismiss

    let note: DecryptedNote

    @State private var versions: [NoteVersionRecord] = []
    @State private var selectedVersion: NoteVersionRecord?
    @State private var previewContent: String?
    @State private var isRestoring = false

    var body: some View {
        NavigationStack {
            List {
                ForEach(versions.reversed()) { version in
                    Button {
                        selectedVersion = version
                        decryptPreview(version)
                    } label: {
                        VStack(alignment: .leading, spacing: 4) {
                            HStack {
                                Text(version.historyTitle)
                                    .font(.headline)
                                Spacer()
                                Text(version.reason)
                                    .font(.caption)
                                    .foregroundStyle(.secondary)
                                    .padding(.horizontal, 6)
                                    .padding(.vertical, 2)
                                    .background(.quaternary)
                                    .clipShape(Capsule())
                            }
                            Text(version.historyDate)
                                .font(.caption)
                                .foregroundStyle(.tertiary)
                        }
                    }
                    .foregroundStyle(.primary)
                }
            }
            .listStyle(.insetGrouped)
            .navigationTitle(L.versionHistoryTitle)
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .cancellationAction) {
                    Button(L.versionHistoryDone) { dismiss() }
                }
            }
            .overlay {
                if versions.isEmpty {
                    ContentUnavailableView(
                        L.versionHistoryNoVersions,
                        systemImage: "clock.arrow.circlepath",
                        description: Text(L.versionHistoryNoVersionsDescription)
                    )
                }
            }
            .sheet(item: $selectedVersion) { version in
                VersionPreviewSheet(
                    version: version,
                    content: previewContent ?? "",
                    isRestoring: isRestoring,
                    onRestore: { restore(version) }
                )
            }
            .onAppear {
                loadVersions()
            }
        }
        // A sheet covers MainView's toast, so this has its own, as
        // RecycleBinView does.
        .overlay {
            ToastView()
        }
    }

    /// Can take a while, as files may have to come from the server.
    private func restore(_ version: NoteVersionRecord) {
        guard !isRestoring else { return }
        isRestoring = true
        Task {
            defer { isRestoring = false }
            do {
                try await appState.restoreVersion(noteId: note.id, version: version)
                dismiss()
            } catch {
                // Close the preview, or it would cover the toast.
                selectedVersion = nil
                if case AppStateError.versionAttachmentUnavailable = error {
                    appState.reportError(error.localizedDescription)
                } else {
                    appState.reportError(L.errorCouldntRestoreVersion)
                }
            }
        }
    }

    private func loadVersions() {
        guard let versionRepo = appState.versionRepo else { return }
        versions = (try? versionRepo.getVersions(noteId: note.id)) ?? []
    }

    private func decryptPreview(_ version: NoteVersionRecord) {
        guard let key = appState.keyManager.masterKey else { return }
        do {
            let enc = try CryptoService.parseEncryptedJSON(version.content)
            previewContent = try CryptoService.decryptText(enc, key: key)
        } catch {
            previewContent = L.versionHistoryCouldntDecrypt
        }
    }
}

// MARK: - How a Version Is Listed

extension NoteVersionRecord {

    /// A device-local version has no number of its own to show.
    var historyTitle: String {
        isDeviceLocal ? L.versionHistoryDeviceOnly : L.versionHistoryVersion(version)
    }

    /// With seconds, as several device-local versions can share a minute.
    var historyDate: String {
        guard let date = Date(iso8601: createdAt) else { return createdAt }
        let fmt = DateFormatter()
        fmt.dateStyle = .medium
        fmt.timeStyle = .medium
        return fmt.string(from: date)
    }
}

// MARK: - Version Preview Sheet

private struct VersionPreviewSheet: View {
    let version: NoteVersionRecord
    let content: String
    let isRestoring: Bool
    let onRestore: () -> Void
    @Environment(\.dismiss) private var dismiss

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
    }
}
