import UIKit
import UniformTypeIdentifiers

/// Reads attachable content (images, PDFs) from the general pasteboard.
///
/// Runestone's editor only pastes strings, so images copied from other
/// apps are attached by `EditorTextView` and the editor's menu instead.
@MainActor
enum PasteboardService {

    struct PastedItem {
        let data: Data
        let filename: String
        let mimeType: String
    }

    /// Whether the pasteboard holds content that can be attached to a note.
    /// Only inspects types — does not read data, so no paste banner is shown.
    static var hasAttachableContent: Bool { hasAttachableContent(in: .general) }

    static func hasAttachableContent(in pasteboard: UIPasteboard) -> Bool {
        pasteboard.hasImages
            || pasteboard.contains(pasteboardTypes: [UTType.pdf.identifier])
    }

    /// Whether a picture this size can be turned into a PNG, which holds all of
    /// it in memory at once: four bytes a pixel, so this allows about 200 MB.
    /// Anything it could make would be over the attachment limit many times.
    static func canReencode(pixels: CGSize) -> Bool {
        let count = pixels.width * pixels.height
        return count.isFinite && count > 0 && count <= 50_000_000
    }

    /// Extract attachable items. Reading contents may show the iOS paste banner.
    static func readItems(from pasteboard: UIPasteboard = .general, now: Date = Date()) -> [PastedItem] {
        var items: [PastedItem] = []

        let formatter = DateFormatter()
        formatter.dateFormat = "yyyyMMdd-HHmmss"
        formatter.locale = Locale(identifier: "en_GB_POSIX")
        let stamp = formatter.string(from: now)

        // Asked for once, and only if something needs it: each asking hands
        // back every picture on the pasteboard, decoded.
        var fetchedImages: [UIImage]??
        func image(at index: Int) -> UIImage? {
            if fetchedImages == nil { fetchedImages = .some(pasteboard.images) }
            guard let images = fetchedImages ?? nil, index < images.count else { return nil }
            return images[index]
        }

        for index in 0..<pasteboard.numberOfItems {
            let suffix = pasteboard.numberOfItems > 1 ? "-\(index + 1)" : ""
            let itemSet = IndexSet(integer: index)

            if let data = pasteboard.data(forPasteboardType: UTType.png.identifier, inItemSet: itemSet)?.first {
                items.append(PastedItem(data: data, filename: "pasted-\(stamp)\(suffix).png", mimeType: "image/png"))
            } else if let data = pasteboard.data(forPasteboardType: UTType.jpeg.identifier, inItemSet: itemSet)?.first {
                items.append(PastedItem(data: data, filename: "pasted-\(stamp)\(suffix).jpg", mimeType: "image/jpeg"))
            } else if let image = image(at: index),
                      canReencode(pixels: CGSize(width: image.size.width * image.scale, height: image.size.height * image.scale)),
                      let data = image.pngData() {
                // Image in a non-PNG/JPEG representation — re-encode as PNG
                items.append(PastedItem(data: data, filename: "pasted-\(stamp)\(suffix).png", mimeType: "image/png"))
            } else if let data = pasteboard.data(forPasteboardType: UTType.pdf.identifier, inItemSet: itemSet)?.first {
                items.append(PastedItem(data: data, filename: "pasted-\(stamp)\(suffix).pdf", mimeType: "application/pdf"))
            }
        }
        return items
    }
}
