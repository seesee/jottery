import QuickLook
import SwiftUI
import UniformTypeIdentifiers

/// The pages of an old version of a Drawing note, to look at. They're drawn from the
/// version's own files, never the note's, and a page that is tapped opens in Quick Look.
struct VersionPagesView: View {
    @Environment(AppState.self) private var appState
    @Environment(\.dynamicTypeSize) private var textSize
    let version: VersionPages
    /// Those of the version.
    let attachments: [AttachmentRef]
    let pictures: VersionPictures
    /// No page is opened then: the browser closes when it's done.
    let isRestoring: Bool

    /// By `AttachmentRef.data`: another version can have another file under the same id.
    /// Has nothing on a file that hasn't been looked for yet.
    @State private var states: [String: VersionPictureState] = [:]
    /// Files that are here, but can't be read or hold no picture.
    @State private var failed: Set<String> = []
    @State private var opening: Task<Void, Never>?
    @State private var previewURL: URL?
    @State private var previewFile: PreviewFile?

    var body: some View {
        ScrollView {
            VStack(alignment: .leading, spacing: 16) {
                if let summary {
                    Text(summary).font(.subheadline).foregroundStyle(.secondary)
                }
                if version.pages.isEmpty {
                    Text(L.versionNoPages)
                        .foregroundStyle(.secondary)
                        .frame(maxWidth: .infinity)
                        .padding(.top, 48)
                } else {
                    grid
                }
            }
            .padding()
        }
        .task { await pictures.find(shownFiles, in: appState) { states[$0.data] = $1 } }
        .quickLookPreview($previewURL)
        .onChange(of: previewURL) { _, shown in
            if shown == nil { previewFile = nil }
        }
        .onChange(of: isRestoring) { _, isRestoring in
            if isRestoring { opening?.cancel() }
        }
        .onDisappear { opening?.cancel() }
    }

    private var summary: String? {
        switch (version.changedCount, version.removedCount) {
        case (0, 0): nil
        case (let changed, 0): L.versionPagesChanged(changed)
        case (0, let removed): L.versionPagesRemoved(removed)
        case (let changed, let removed): L.versionPagesChanged(changed, removed: removed)
        }
    }

    /// A page can only be a picture. Anything else isn't fetched, and can't be shown.
    private func file(of page: VersionPages.Page) -> AttachmentRef? {
        DrawingFile.attachment(page.attachmentId, in: attachments.filter { $0.mimeType.hasPrefix("image/") })
    }

    private var shownFiles: [AttachmentRef] {
        var seen = Set<String>()
        return version.pages.compactMap(file(of:)).filter { seen.insert($0.data).inserted }
    }

    // MARK: - A page

    /// What the grid shows of a page.
    private struct Cell {
        let page: VersionPages.Page
        let number: Int
        let file: AttachmentRef?
        /// What there is to say in place of its picture.
        let problem: String?
        let isHere: Bool
    }

    private var grid: some View {
        // Worked out here and not in the grid, which makes its cells later. If nothing but
        // they had read the states, a change before that could leave a cell as it was.
        let cells = version.pages.enumerated().map { index, page in
            let file = file(of: page)
            return Cell(
                page: page, number: index + 1, file: file, problem: problem(with: file),
                isHere: file.map { states[$0.data] == .here && !failed.contains($0.data) } ?? false
            )
        }
        let width: CGFloat = textSize.isAccessibilitySize ? 240 : 140
        return LazyVGrid(columns: [GridItem(.adaptive(minimum: width, maximum: 320), spacing: 16, alignment: .top)], spacing: 16) {
            // Two pages can have one id, so they go by their place
            ForEach(cells, id: \.number) { cell($0) }
        }
    }

    @ViewBuilder
    private func cell(_ cell: Cell) -> some View {
        let (page, number, problem) = (cell.page, cell.number, cell.problem)
        let place = L.drawingPageOf(number, version.pages.count)
        let value = [page.isChanged ? L.versionPageChanged : nil, problem].compactMap(\.self).joined(separator: ", ")

        Group {
            if let file = cell.file, cell.isHere {
                Button { open(file) } label: {
                    labelled(page, number: number) {
                        VersionPageThumbnail(file: file) { failed.insert(file.data) }
                    }
                }
                .buttonStyle(.plain)
                .disabled(isRestoring)
            } else {
                labelled(page, number: number) { notice(problem ?? "", isFetching: problem == L.versionFetching) }
                    .accessibilityElement(children: .ignore)
            }
        }
        .accessibilityLabel(page.label.isEmpty ? place : "\(place), \(page.label)")
        .accessibilityValue(value)
    }

    /// What there is to say in place of a page's picture, if it isn't there to show.
    /// Nothing before anybody has looked, or a page that is here would claim to be fetched.
    private func problem(with file: AttachmentRef?) -> String? {
        guard let file, !failed.contains(file.data) else { return L.attachmentsDecryptFailed }
        return switch states[file.data] {
        case .here, nil: nil
        case .fetching: L.versionFetching
        case .unreachable: L.versionUnreachable
        case .notOnServer: L.versionNeverUploaded
        }
    }

    private func labelled(
        _ page: VersionPages.Page, number: Int, @ViewBuilder picture: () -> some View
    ) -> some View {
        VStack(spacing: 6) {
            picture()
                .overlay {
                    if page.isChanged {
                        RoundedRectangle(cornerRadius: 6).strokeBorder(Self.markColour, lineWidth: 2)
                    }
                }
            if page.isChanged {
                Text(L.versionChanged)
                    .font(.caption.bold())
                    .foregroundStyle(.white)
                    .padding(.horizontal, 8)
                    .padding(.vertical, 2)
                    .background(Self.markColour, in: Capsule())
            }
            Text(page.label.isEmpty ? L.drawingPageLabel(number) : page.label)
                .font(.subheadline)
                .lineLimit(textSize.isAccessibilitySize ? 3 : 1)
                .foregroundStyle(.primary)
        }
        .contentShape(Rectangle())
    }

    /// Dark enough for white words in either theme, as the accent colour isn't.
    private static let markColour = Color(red: 0.11, green: 0.31, blue: 0.85)

    /// As large as a page, or larger if the words need it.
    private func notice(_ words: String, isFetching: Bool) -> some View {
        ZStack {
            Color.clear.aspectRatio(DrawingPageThumbnail.aspectRatio, contentMode: .fit)
            VStack(spacing: 8) {
                if isFetching { ProgressView() }
                Text(words)
                    .font(.caption)
                    .multilineTextAlignment(.center)
                    .fixedSize(horizontal: false, vertical: true)
            }
            .padding(8)
        }
        .background(Color(.secondarySystemBackground), in: RoundedRectangle(cornerRadius: 6))
        .overlay {
            RoundedRectangle(cornerRadius: 6)
                .strokeBorder(Color(.separator), style: StrokeStyle(lineWidth: 1, dash: [6, 4]))
        }
    }

    // MARK: - Opening one

    private func open(_ file: AttachmentRef) {
        opening?.cancel()
        opening = Task {
            let read = await appState.readDrawing(file.byFile)
            // It may have been closed or locked meanwhile
            guard !Task.isCancelled, !appState.isLocked else { return }
            switch read {
            case .success(let bytes):
                do {
                    let url = try appState.temporaryFiles.write(bytes, named: Self.name(for: file))
                    previewFile = PreviewFile(url: url, files: appState.temporaryFiles)
                    previewURL = url
                } catch {
                    appState.reportError(L.attachmentsDecryptFailed)
                }
            case .failure(let problem): appState.reportError(problem.message)
            }
        }
    }

    /// Quick Look goes by the extension, which a name that can't be read hasn't got.
    private static func name(for file: AttachmentRef) -> String {
        guard (file.filename as NSString).pathExtension.isEmpty,
              let ending = UTType(mimeType: file.mimeType)?.preferredFilenameExtension else { return file.filename }
        return "\(file.filename).\(ending)"
    }
}

/// A decrypted page on its way to Quick Look, removed when nothing holds on to this. A
/// view that is taken away with Quick Look open hears nothing of its closing.
private final class PreviewFile: Sendable {
    private let url: URL
    private let files: TemporaryFiles

    init(url: URL, files: TemporaryFiles) {
        self.url = url
        self.files = files
    }

    deinit { files.remove(url) }
}

private extension AttachmentRef {
    /// Known by its file instead of its id, for what remembers things by id: the note can
    /// have another file under this one's.
    var byFile: AttachmentRef {
        AttachmentRef(id: data, filename: filename, mimeType: mimeType, size: size, data: data)
    }
}

/// A small picture of a page's file, on white paper in any theme.
private struct VersionPageThumbnail: View {
    @Environment(AppState.self) private var appState
    let file: AttachmentRef
    /// It can't be read, or is no picture.
    let onFailed: () -> Void

    @State private var image: UIImage?

    var body: some View {
        Color.white
            .aspectRatio(DrawingPageThumbnail.aspectRatio, contentMode: .fit)
            .overlay {
                if let image {
                    Image(uiImage: image).resizable().scaledToFit().padding(6)
                }
            }
            .clipShape(RoundedRectangle(cornerRadius: 6))
            .overlay { RoundedRectangle(cornerRadius: 6).strokeBorder(Color(.separator)) }
            .accessibilityHidden(true)
            .task { await load() }
    }

    private func load() async {
        guard let repo = appState.attachmentRepo, let key = appState.keyManager.masterKey else { return }
        let blobId = file.data
        let drawn = await appState.versionThumbnails.image(for: file.byFile) {
            guard let blob = try repo.getBlob(id: blobId) else { return nil }
            return try CryptoService.decrypt(
                CryptoService.parseEncryptedJSON(String(decoding: blob, as: UTF8.self)), key: key
            )
        }
        guard !Task.isCancelled, !appState.isLocked else { return }
        if let drawn { image = drawn } else { onFailed() }
    }
}
