import Foundation
import UniformTypeIdentifiers

/// One thing handed to the share extension. `NSItemProvider` is the real one;
/// tests have their own, as the system's can't be made to fail to order.
@MainActor
protocol SharedItemProvider {
    func has(_ type: UTType) -> Bool
    /// A file for `type`, which only exists until `use` returns. Nil if the
    /// provider couldn't produce one.
    func withFile<T: Sendable>(of type: UTType, _ use: @escaping @Sendable (URL?) -> T) async -> T
    func url() async -> URL?
    func text() async -> String?
}

/// Turns what was shared into one staged item, and says how it went. Here and
/// not in the extension's view controller so that it can be tested.
@MainActor
enum SharedItemStager {

    enum Outcome: Equatable {
        /// Nothing was shared that Jottery takes. Nothing to say.
        case nothing
        /// Nothing could be staged, or the item couldn't be finished.
        case failed
        case saved
        /// Some of it was staged, and some couldn't be.
        case partlySaved
    }

    /// Each provider is taken as the first of these it offers: an image, a
    /// file, a link, text. A file over the attachment limit counts as one that
    /// couldn't be saved: the app would refuse it on import, long after the
    /// extension had said "Saved".
    static func stage(_ providers: [any SharedItemProvider], in staging: SharedInboxStore.Staging) async -> Outcome {
        var text: String?
        var urls: [String] = []
        var files: [SharedInboxStore.Manifest.File] = []
        var failures = 0

        for provider in providers {
            if provider.has(.image) {
                if let file = await stageFile(from: provider, type: .image, fallbackName: "shared-image", index: files.count, in: staging) {
                    files.append(file)
                } else {
                    failures += 1
                }
            } else if provider.has(.fileURL) {
                if let file = await stageFile(from: provider, type: .data, fallbackName: "shared-file", index: files.count, in: staging) {
                    files.append(file)
                } else {
                    failures += 1
                }
            } else if provider.has(.url) {
                if let url = await provider.url() {
                    urls.append(url.absoluteString)
                } else {
                    failures += 1
                }
            } else if provider.has(.plainText) {
                if let string = await provider.text() {
                    text = [text, string].compactMap { $0 }.joined(separator: "\n")
                } else {
                    failures += 1
                }
            }
        }

        guard text != nil || !urls.isEmpty || !files.isEmpty else {
            staging.discard()
            return failures > 0 ? .failed : .nothing
        }

        do {
            try staging.commit(text: text, urls: urls, files: files)
        } catch {
            staging.discard()
            return .failed
        }
        return failures > 0 ? .partlySaved : .saved
    }

    /// Copy a provider's file into the staged item. The file is copied, never
    /// read: extensions get very little memory, and a video would be fatal.
    private static func stageFile(
        from provider: any SharedItemProvider,
        type: UTType,
        fallbackName: String,
        index: Int,
        in staging: SharedInboxStore.Staging
    ) async -> SharedInboxStore.Manifest.File? {
        await provider.withFile(of: type) { url in
            guard let url else { return nil }
            let filename = url.lastPathComponent.isEmpty ? fallbackName : url.lastPathComponent
            return try? staging.add(
                copying: url, index: index, filename: filename,
                mimeType: AttachmentLimits.mimeType(forFilename: filename)
            )
        }
    }
}
