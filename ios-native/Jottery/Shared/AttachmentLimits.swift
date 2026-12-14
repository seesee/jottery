import Foundation
import UniformTypeIdentifiers

/// How big an attachment may be, as on the web. Shared with the share
/// extension, so that it refuses what the app would only throw away later.
enum AttachmentLimits {
    static let maxBytes = 10 * 1024 * 1024

    /// Whether the file at `url` is over the limit, without reading it. A file
    /// whose size can't be told is let through, to be measured when it's read.
    static func isTooLarge(_ url: URL) -> Bool {
        guard let size = try? url.resourceValues(forKeys: [.fileSizeKey]).fileSize else { return false }
        return size > maxBytes
    }

    /// The MIME type a filename's extension stands for.
    static func mimeType(forFilename filename: String, fallback: String = "application/octet-stream") -> String {
        UTType(filenameExtension: (filename as NSString).pathExtension)?.preferredMIMEType ?? fallback
    }
}
