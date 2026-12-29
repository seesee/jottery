import SwiftUI

/// An old version of a Markdown note as its preview, with the version's own pictures.
/// Nothing in it can be edited, and its note links lead nowhere.
struct VersionMarkdownView: View {
    @Environment(AppState.self) private var appState
    let content: String
    /// Those of the version.
    let attachments: [AttachmentRef]
    let pictures: VersionPictures

    /// The pictures in the text, under their ids as the text writes them, which is how the
    /// preview looks for them: a file once for each spelling. Nil until the text has been
    /// read for them.
    @State private var pictured: [AttachmentRef]?
    /// By `AttachmentRef.data`.
    @State private var states: [String: VersionPictureState] = [:]
    /// Goes up with every file that arrives.
    @State private var arrivals = 0

    var body: some View {
        VStack(alignment: .leading, spacing: 0) {
            if states.values.contains(.fetching) {
                HStack(spacing: 8) {
                    ProgressView()
                    Text(L.versionFetching)
                }
                .font(.footnote)
                .foregroundStyle(.secondary)
                .padding(.horizontal)
                .padding(.bottom, 8)
            }
            if let missing {
                Label(missing, systemImage: "exclamationmark.triangle")
                    .font(.footnote)
                    .padding(.horizontal)
                    .padding(.bottom, 8)
            }
            if let pictured {
                MarkdownPreviewView(
                    content: content,
                    fontSize: appState.editorFontSize,
                    attachments: pictured,
                    attachmentRepo: appState.attachmentRepo,
                    encryptionKey: appState.keyManager.masterKey,
                    noteTitles: appState.noteTitles(linkedFrom: content),
                    // The preview looks again for what it lacks when this changes. It is
                    // no time here: only a sync is dated.
                    lastSyncAt: Date(timeIntervalSinceReferenceDate: Double(arrivals)),
                    isUnlocked: { [weak appState] in appState?.isLocked == false }
                )
            } else {
                ProgressView().frame(maxWidth: .infinity, maxHeight: .infinity)
            }
        }
        .task { await load() }
    }

    /// How many can't be had, and why.
    private var missing: String? {
        let reasons = [(VersionPictureState.unreachable, L.versionUnreachable), (.notOnServer, L.versionNeverUploaded)]
        let lines = reasons.compactMap { state, reason in
            let count = states.values.count { $0 == state }
            return count > 0 ? "\(L.versionPicturesMissing(count)) \(reason)" : nil
        }
        return lines.isEmpty ? nil : lines.joined(separator: " ")
    }

    private func load() async {
        let content = content
        let ids = await Task.detached(priority: .userInitiated) { VersionPages.picturedSpellings(inMarkdown: content) }.value
        guard !Task.isCancelled else { return }

        let images = attachments.filter { $0.mimeType.hasPrefix("image/") }
        let found = ids.compactMap { id in DrawingFile.attachment(id, in: images).map { (id: id, file: $0) } }
        pictured = found.map { id, file in
            AttachmentRef(id: id, filename: file.filename, mimeType: file.mimeType, size: file.size, data: file.data)
        }
        var seen = Set<String>()
        let files = found.map(\.file).filter { seen.insert($0.data).inserted }
        await pictures.find(files, in: appState) { file, state in
            if state == .here, states[file.data] == .fetching { arrivals += 1 }
            states[file.data] = state
        }
    }
}
