import SwiftUI

/// A small picture of a page's file, read and drawn off the main actor once the page
/// comes into view. The paper is white in any theme. What it says is for the page's
/// button, so VoiceOver skips this.
struct DrawingPageThumbnail: View {
    @Environment(AppState.self) private var appState
    /// Nil for a page that has no file yet, or that the note doesn't list.
    let attachment: AttachmentRef?
    let status: DrawingPages.Page.Status

    /// A page's width and height, as in `ink/`.
    static let aspectRatio: CGFloat = 1000 / 1414

    @State private var image: UIImage?

    private struct Source: Equatable {
        let id: String?
        let isMissing: Bool
    }

    var body: some View {
        Color.white
            .aspectRatio(Self.aspectRatio, contentMode: .fit)
            .overlay {
                if status == .missing {
                    VStack(spacing: 8) {
                        Image(systemName: "icloud.and.arrow.down")
                            .font(.title2)
                        Text(L.inkNotSynced)
                            .font(.caption)
                            .multilineTextAlignment(.center)
                            .minimumScaleFactor(0.7)
                    }
                    .foregroundStyle(Color(white: 0.35))
                    .padding(8)
                } else if status == .new {
                    Image(systemName: "scribble.variable")
                        .font(.title)
                        .foregroundStyle(Color(white: 0.55))
                } else if let image {
                    Image(uiImage: image)
                        .resizable()
                        .scaledToFit()
                        .padding(6)
                }
            }
            .clipShape(RoundedRectangle(cornerRadius: 6))
            .overlay { RoundedRectangle(cornerRadius: 6).strokeBorder(Color(.separator)) }
            .accessibilityHidden(true)
            // The old picture stays until there's another, or it would flicker with every save
            .task(id: Source(id: attachment?.id, isMissing: status == .missing)) { await load() }
    }

    private func load() async {
        guard let attachment, status != .missing,
              let repo = appState.attachmentRepo, let key = appState.keyManager.masterKey else {
            image = nil
            return
        }
        let blobId = attachment.data
        let drawn = await appState.pageThumbnails.image(for: attachment) {
            guard let blob = try repo.getBlob(id: blobId) else { return nil }
            return try CryptoService.decrypt(
                CryptoService.parseEncryptedJSON(String(decoding: blob, as: UTF8.self)), key: key
            )
        }
        if !Task.isCancelled { image = drawn }
    }
}
