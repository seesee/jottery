import SwiftUI

struct VersionHistoryView: View {
    @Environment(AppState.self) private var appState
    @Environment(\.dismiss) private var dismiss
    @Environment(\.dynamicTypeSize) private var textSize

    let note: DecryptedNote

    @State private var versions: [NoteVersionRecord] = []
    @State private var selected: Selected?
    @State private var isRestoring = false
    @State private var pictures: VersionPictures

    init(note: DecryptedNote, pictures: VersionPictures = VersionPictures()) {
        self.note = note
        _pictures = State(initialValue: pictures)
    }

    /// All that the version's screen is given. Only what's in the item is sure to be as it
    /// was set: nothing else the button sets need have reached the sheet when it's made.
    private struct Selected: Identifiable {
        let version: NoteVersionRecord
        /// The one listed next below it, if any.
        let before: NoteVersionRecord?
        var id: String { version.id }
    }

    var body: some View {
        NavigationStack {
            List {
                ForEach(versions.reversed()) { version in
                    Button {
                        select(version)
                    } label: {
                        VStack(alignment: .leading, spacing: 4) {
                            // The words for a reason can be long, and need the width at large sizes
                            let line = textSize.isAccessibilitySize
                                ? AnyLayout(VStackLayout(alignment: .leading, spacing: 4)) : AnyLayout(HStackLayout())
                            line {
                                Text(version.historyTitle)
                                    .font(.headline)
                                if !textSize.isAccessibilitySize { Spacer() }
                                Text(version.historyReason)
                                    .font(.caption)
                                    .foregroundStyle(.secondary)
                                    .fixedSize(horizontal: false, vertical: true)
                                    .padding(.horizontal, 6)
                                    .padding(.vertical, 2)
                                    .background(.quaternary, in: RoundedRectangle(cornerRadius: 10))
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
            .sheet(item: $selected) { selected in
                VersionDetailView(
                    version: selected.version, before: selected.before, pictures: pictures, isRestoring: $isRestoring
                ) { restore(selected.version) }
            }
            .onChange(of: appState.isLocked) { _, isLocked in
                if isLocked { selected = nil }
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
                selected = nil
                if case AppStateError.versionAttachmentUnavailable = error {
                    appState.reportError(error.localizedDescription)
                } else {
                    appState.reportError(L.errorCouldntRestoreVersion)
                }
            }
        }
    }

    private func select(_ version: NoteVersionRecord) {
        let index = versions.firstIndex { $0.id == version.id } ?? 0
        selected = Selected(version: version, before: index > 0 ? versions[index - 1] : nil)
    }

    private func loadVersions() {
        guard let versionRepo = appState.versionRepo else { return }
        versions = (try? versionRepo.getVersions(noteId: note.id)) ?? []
    }
}

// MARK: - How a Version Is Listed

extension NoteVersionRecord {

    /// A device-local version has no number of its own to show.
    var historyTitle: String {
        isDeviceLocal ? L.versionHistoryDeviceOnly : L.versionHistoryVersion(version)
    }

    /// Why it was kept. The reasons are listed in docs/backup-format.md, and one that isn't
    /// reads as "Saved", as on the web.
    var historyReason: String {
        switch reason {
        case "sync": L.versionReasonSynced
        case "pre-replace": L.versionReasonDrawingChange
        case "pre-overwrite": L.versionReasonOverwrite
        case "pre-restore": L.versionReasonRestore
        case "sync-conflict-resolved", "conflict": L.versionReasonConflict
        default: L.versionReasonSaved
        }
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
