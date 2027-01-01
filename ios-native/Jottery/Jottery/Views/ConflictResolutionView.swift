import SwiftUI

struct ConflictResolutionView: View {
    @Environment(AppState.self) private var appState
    @Environment(\.dismiss) private var dismiss

    var body: some View {
        NavigationStack {
            List {
                if appState.pendingConflicts.isEmpty {
                    ContentUnavailableView(
                        L.conflictNoConflicts,
                        systemImage: "checkmark.circle",
                        description: Text(L.conflictNoConflictsDescription)
                    )
                } else {
                    ForEach(appState.pendingConflicts) { conflict in
                        NavigationLink {
                            ConflictDetailView(conflict: conflict)
                        } label: {
                            ConflictRowView(conflict: conflict)
                        }
                    }
                }
            }
            .listStyle(.insetGrouped)
            .navigationTitle(L.conflictTitle)
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .cancellationAction) {
                    Button(L.versionHistoryDone) { dismiss() }
                }
            }
        }
    }
}

// MARK: - Conflict Row

private struct ConflictRowView: View {
    let conflict: ConflictInfo

    var body: some View {
        VStack(alignment: .leading, spacing: 4) {
            Text(noteTitle(from: conflict.localContent))
                .font(.headline)
                .lineLimit(1)

            HStack(spacing: 16) {
                Label {
                    Text(formattedDate(conflict.localModifiedAt))
                } icon: {
                    Image(systemName: "iphone")
                }
                .font(.caption)
                .foregroundStyle(.secondary)

                Label {
                    Text(formattedDate(conflict.serverModifiedAt))
                } icon: {
                    Image(systemName: "cloud")
                }
                .font(.caption)
                .foregroundStyle(.secondary)
            }

            if !conflict.localTags.isEmpty || !conflict.serverTags.isEmpty {
                HStack(spacing: 4) {
                    ForEach(Array(Set(conflict.localTags + conflict.serverTags)).sorted().prefix(3), id: \.self) { tag in
                        Text("#\(tag)")
                            .font(.caption2)
                            .foregroundStyle(.secondary)
                    }
                }
            }
        }
        .padding(.vertical, 2)
    }

    private func noteTitle(from content: String) -> String {
        DecryptedNote.displayTitle(content: content, tags: [])
    }

    private func formattedDate(_ iso: String) -> String {
        guard let date = Date(iso8601: iso) else { return iso }
        let formatter = DateFormatter()
        formatter.dateStyle = .short
        formatter.timeStyle = .short
        return formatter.string(from: date)
    }
}

// MARK: - Conflict Detail

struct ConflictDetailView: View {
    @Environment(AppState.self) private var appState
    @Environment(\.dismiss) private var dismiss
    /// As it is now. What is shown, and answered, is `conflict`.
    private let latest: ConflictInfo

    @State private var conflict: ConflictInfo
    @State private var version: ConflictVersion
    @State private var problem: Problem?
    /// Another tap meanwhile would answer something else.
    @State private var isResolving = false

    private enum Problem {
        case couldntResolve
        /// Nothing was done, and the other side is now another.
        case changed
        /// Settled by now, by another device or a sync.
        case over

        var text: String {
            switch self {
            case .couldntResolve: L.conflictCouldntResolve
            case .changed: L.account(.conflictChanged)
            case .over: L.account(.conflictOver)
            }
        }
    }

    init(conflict: ConflictInfo, showing version: ConflictVersion = .local) {
        latest = conflict
        _version = State(initialValue: version)
        _conflict = State(initialValue: conflict)
    }

    /// Only a sealed account says so of the other side itself.
    private var isDeletion: Bool { conflict.serverDeletedForGoodAt != nil && appState.account.isJoined }

    /// What is left of the note when the choices need the room: about a line of it.
    @ScaledMetric private var leastOfTheNote: CGFloat = 40

    private var shownSideIsUnreadable: Bool {
        switch version {
        case .local: conflict.localUnreadable
        case .server: conflict.serverUnreadable
        case .ancestor: false  // An ancestor that won't open isn't offered at all.
        }
    }

    var body: some View {
        VStack(spacing: 0) {
            // Toggle between local, server and where they split, if that's known
            Picker(L.conflictVersion, selection: $version) {
                Text(L.conflictLocal).tag(ConflictVersion.local)
                Text(L.conflictServer).tag(ConflictVersion.server)
                if conflict.versions.contains(.ancestor) {
                    Text(L.conflictAncestor).tag(ConflictVersion.ancestor)
                }
            }
            .pickerStyle(.segmented)
            .padding()

            // Content comparison
            ScrollView {
                VStack(alignment: .leading, spacing: 12) {
                    // Metadata
                    HStack {
                        if let modifiedAt = conflict.modifiedAt(of: version) {
                            Label(formattedDate(modifiedAt), systemImage: "clock")
                                .font(.caption)
                                .foregroundStyle(.secondary)
                        }

                        Spacer()

                        let tags = isDeletion && version == .server ? [] : conflict.tags(of: version)
                        if !tags.isEmpty {
                            HStack(spacing: 4) {
                                ForEach(tags, id: \.self) { tag in
                                    Text("#\(tag)")
                                        .font(.caption)
                                        .foregroundStyle(.blue)
                                }
                            }
                        }
                    }
                    .padding(.horizontal)

                    // Content
                    if isDeletion, version == .server {
                        Label(L.account(.conflictDeleted), systemImage: "trash")
                            .foregroundStyle(.secondary)
                            .padding(.horizontal)
                            .frame(maxWidth: .infinity, alignment: .leading)
                    } else if shownSideIsUnreadable {
                        Label(L.conflictUnreadable, systemImage: "lock.trianglebadge.exclamationmark")
                            .foregroundStyle(.secondary)
                            .padding(.horizontal)
                            .frame(maxWidth: .infinity, alignment: .leading)
                    } else {
                        Text(conflict.content(of: version))
                            .font(.body.monospaced())
                            .padding(.horizontal)
                            .frame(maxWidth: .infinity, alignment: .leading)
                    }
                }
            }
            .frame(minHeight: leastOfTheNote)

            Divider()

            // The note gives way to them, all but a little of it
            ViewThatFits(in: .vertical) {
                choices
                ScrollView { choices }
            }
            .layoutPriority(1)
        }
        .navigationTitle(L.conflictResolve)
        .navigationBarTitleDisplayMode(.inline)
        // An alert, so that no tap meant for what was there before answers what is there now
        .alert(
            problem?.text ?? "", isPresented: Binding(get: { problem != nil }, set: { if !$0 { problem = nil } }), presenting: problem
        ) { problem in
            Button(L.versionHistoryDone, role: .cancel) { if problem == .over { dismiss() } }
        }
        .onChange(of: latest.serverSide) { _, _ in
            conflict = latest
            if appState.account.isJoined, !isResolving { problem = .changed }
        }
    }

    private var choices: some View {
        choiceButtons
            // Nor can what has just changed be answered before that has been seen
            .disabled(isResolving || problem != nil)
            .padding()
    }

    private var choiceButtons: some View {
        VStack(spacing: 8) {
            Button {
                resolveConflict(strategy: .keepLocal)
            } label: {
                Label(L.conflictKeepLocal, systemImage: "iphone")
                    .frame(maxWidth: .infinity)
            }
            .buttonStyle(.borderedProminent)
            .disabled(!conflict.allows(.keepLocal))

            Button {
                resolveConflict(strategy: .keepServer)
            } label: {
                Label(isDeletion ? L.account(.conflictAcceptDeletion) : L.conflictKeepServer, systemImage: isDeletion ? "trash" : "cloud")
                    .frame(maxWidth: .infinity)
            }
            .buttonStyle(.bordered)
            .disabled(!conflict.allows(.keepServer))

            if conflict.offersBothDrawings, !isDeletion {
                Button {
                    resolveConflict(strategy: .keepBothDrawings)
                } label: {
                    Label(L.conflictKeepBothDrawings, systemImage: "scribble.variable")
                        .frame(maxWidth: .infinity)
                }
                .buttonStyle(.bordered)
                .disabled(!conflict.allows(.keepBothDrawings))
                .accessibilityHint(L.conflictKeepBothDrawingsDescription)

                Text(L.conflictKeepBothDrawingsDescription)
                    .font(.footnote)
                    .foregroundStyle(.secondary)
                    .multilineTextAlignment(.center)
                    .fixedSize(horizontal: false, vertical: true)
                    // VoiceOver reads it with the button
                    .accessibilityHidden(true)
            }

            if !isDeletion {
                Button {
                    resolveConflict(strategy: .keepBoth)
                } label: {
                    Label(L.conflictKeepBoth, systemImage: "doc.on.doc")
                        .frame(maxWidth: .infinity)
                }
                .buttonStyle(.bordered)
                .tint(.secondary)
                .disabled(!conflict.allows(.keepBoth))
            }
        }
    }

    private func resolveConflict(strategy: ConflictResolutionStrategy) {
        guard !isResolving else { return }
        isResolving = true
        Task {
            defer { isResolving = false }
            do {
                let isDone = try await appState.resolveConflict(noteId: conflict.id, strategy: strategy, shown: conflict)
                if isDone || !appState.account.isJoined { dismiss() } else { problem = .over }
            } catch ConflictResolutionError.changed {
                if let now = appState.pendingConflicts.first(where: { $0.id == conflict.id }) {
                    (conflict, problem) = (now, .changed)
                } else {
                    problem = .over
                }
            } catch {
                // It stays waiting, so the user can try again.
                problem = .couldntResolve
            }
        }
    }

    private func formattedDate(_ iso: String) -> String {
        guard let date = Date(iso8601: iso) else { return iso }
        let formatter = DateFormatter()
        formatter.dateStyle = .medium
        formatter.timeStyle = .medium
        return formatter.string(from: date)
    }
}
