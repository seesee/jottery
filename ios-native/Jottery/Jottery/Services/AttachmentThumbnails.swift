import ImageIO
import Observation
import UIKit

/// Small pictures of a note's attachments, for the list under the editor.
///
/// A thumbnail shows what's inside an encrypted attachment, so it's drawn here in
/// the app, from decrypted bytes that never reach a file, and kept only in memory
/// until the vault locks.
///
/// QuickLookThumbnailing can't be used for this. It hands the work to a system
/// agent, which keeps what it draws: on the iOS 26.4 simulator, after making one
/// for a file in `TemporaryFiles` and removing the file, every pixel was still in
/// `Library/Caches/com.apple.QuickLook.thumbnailcache/thumbnails.data`, outside
/// the app and unencrypted, where a lock can't reach it.
@MainActor @Observable
final class AttachmentThumbnails {

    static let shared = AttachmentThumbnails()

    /// The longest side, in pixels. Enough for the list at any text size.
    nonisolated static let maxPixels = 192
    private let longestSide: Int
    /// Opening a note shouldn't mean decrypting all of something bigger than this.
    /// Older builds had no limit, so it's above the one for new attachments.
    nonisolated static let maxSourceBytes = 32 * 1024 * 1024

    @ObservationIgnored private let images = NSCache<NSString, UIImage>()
    /// Being drawn from bytes that were here already, by attachment id.
    @ObservationIgnored private var priming: [String: (number: Int, task: Task<UIImage?, Never>)] = [:]
    @ObservationIgnored private var primings = 0
    /// Replaced by tests, to hold a picture that is being primed.
    @ObservationIgnored var willPrime: @Sendable () async -> Void = {}
    /// Goes up with every picture that no view asked for, so that they look again.
    private var primed = 0
    /// Attachments whose file couldn't be read, or wasn't here, when last tried. Worth
    /// another try, unlike one that was read and holds no picture. With how often it failed.
    private(set) var unread: [String: Int] = [:]
    /// Moves on when everything is cleared, so a picture still being drawn then
    /// isn't kept.
    @ObservationIgnored private var generation = 0
    /// One at a time, because each holds a whole decrypted file.
    @ObservationIgnored private var lastJob: Task<Outcome, Never>?

    private enum Outcome: Sendable {
        case drawn(UIImage), noPicture, unread
    }

    init(maxPixels: Int = AttachmentThumbnails.maxPixels, countLimit: Int = 200) {
        longestSide = maxPixels
        images.countLimit = countLimit
    }

    /// What's already been drawn for an attachment.
    func cached(_ id: String) -> UIImage? {
        // So that a view which finds nothing hears of one drawn since
        _ = primed
        return images.object(forKey: id as NSString)
    }

    /// Draw one from a file that has just been stored, so that it needn't be read back
    /// and decrypted. Not in turn with the others: the bytes are in memory already.
    @discardableResult
    func prime(_ attachment: AttachmentRef, with data: Data) -> Task<UIImage?, Never>? {
        let id = attachment.id
        let (mimeType, maxPixels) = (attachment.mimeType, longestSide)
        guard Self.canDraw(mimeType) else { return nil }
        let job = Task.detached(priority: .userInitiated) { [willPrime] in
            await willPrime()
            return Self.draw(data, mimeType: mimeType, maxPixels: maxPixels)
        }
        primings += 1
        let number = primings
        let task = Task { () -> UIImage? in
            let image = await job.value
            // Replaced since, or the vault has locked
            guard priming[id]?.number == number else { return image }
            priming[id] = nil
            if let image {
                images.setObject(image, forKey: id as NSString)
                primed += 1
            }
            return image
        }
        priming[id] = (number, task)
        return task
    }

    /// Wait until every picture being primed is ready to be shown.
    func finishPriming() async {
        for (_, task) in priming.values { _ = await task.value }
    }

    /// A thumbnail, or nil if there's no picture to be had, in which case the
    /// list shows an icon. `contents` is the decrypted file, fetched off the main
    /// thread when it's this attachment's turn.
    func image(
        for attachment: AttachmentRef,
        contents: @escaping @Sendable () async throws -> Data?
    ) async -> UIImage? {
        let id = attachment.id
        if let cached = cached(id) { return cached }
        let mimeType = attachment.mimeType
        guard Self.canDraw(mimeType), attachment.size <= Self.maxSourceBytes else { return nil }

        let maxPixels = longestSide
        let started = generation
        if let image = await priming[id]?.task.value { return generation == started ? image : nil }
        guard generation == started, !Task.isCancelled else { return nil }

        let previous = lastJob
        let job = Task.detached(priority: .utility) { () -> Outcome in
            _ = await previous?.value
            guard !Task.isCancelled, let data = try? await contents() else { return .unread }
            return Self.draw(data, mimeType: mimeType, maxPixels: maxPixels).map(Outcome.drawn) ?? .noPicture
        }
        lastJob = job

        let outcome = await withTaskCancellationHandler {
            await job.value
        } onCancel: {
            job.cancel()
        }
        guard generation == started else { return nil }
        switch outcome {
        case .drawn(let image):
            unread[id] = nil
            images.setObject(image, forKey: id as NSString)
            return image
        case .noPicture:
            unread[id] = nil
            return nil
        case .unread:
            if !Task.isCancelled { unread[id, default: 0] += 1 }
            return nil
        }
    }

    func remove(_ id: String) {
        priming[id] = nil
        unread[id] = nil
        images.removeObject(forKey: id as NSString)
    }

    /// Forget every picture, including any still being drawn.
    func removeAll() {
        generation += 1
        priming = [:]
        unread = [:]
        images.removeAllObjects()
    }

    // MARK: - Drawing

    nonisolated static func canDraw(_ mimeType: String) -> Bool {
        mimeType.hasPrefix("image/") || mimeType == "application/pdf"
    }

    nonisolated static func draw(_ data: Data, mimeType: String, maxPixels: Int = maxPixels) -> UIImage? {
        mimeType == "application/pdf" ? drawPDF(data, maxPixels) : drawImage(data, maxPixels)
    }

    private nonisolated static func drawImage(_ data: Data, _ maxPixels: Int) -> UIImage? {
        let options: [CFString: Any] = [
            kCGImageSourceCreateThumbnailFromImageAlways: true,
            kCGImageSourceCreateThumbnailWithTransform: true,
            kCGImageSourceShouldCacheImmediately: true,
            kCGImageSourceThumbnailMaxPixelSize: maxPixels,
        ]
        guard let source = CGImageSourceCreateWithData(data as CFData, nil),
              let image = CGImageSourceCreateThumbnailAtIndex(source, 0, options as CFDictionary) else {
            return nil
        }
        return UIImage(cgImage: image)
    }

    /// The first page. A password-protected file has nothing to show.
    private nonisolated static func drawPDF(_ data: Data, _ maxPixels: Int) -> UIImage? {
        guard let provider = CGDataProvider(data: data as CFData),
              let document = CGPDFDocument(provider),
              document.isUnlocked,
              let page = document.page(at: 1) else {
            return nil
        }
        let box = page.getBoxRect(.cropBox)
        guard box.width > 0, box.height > 0 else { return nil }

        let isSideways = page.rotationAngle % 180 != 0
        let width = isSideways ? box.height : box.width
        let height = isSideways ? box.width : box.height
        let scale = CGFloat(maxPixels) / max(width, height)
        let size = CGSize(width: ceil(width * scale), height: ceil(height * scale))

        let format = UIGraphicsImageRendererFormat()
        format.scale = 1
        format.opaque = true
        return UIGraphicsImageRenderer(size: size, format: format).image { context in
            let bounds = CGRect(origin: .zero, size: size)
            UIColor.white.setFill()
            context.fill(bounds)
            let cgContext = context.cgContext
            cgContext.translateBy(x: 0, y: size.height)
            cgContext.scaleBy(x: 1, y: -1)
            cgContext.scaleBy(x: scale, y: scale)
            let unscaled = CGRect(x: 0, y: 0, width: width, height: height)
            cgContext.concatenate(page.getDrawingTransform(.cropBox, rect: unscaled, rotate: 0, preserveAspectRatio: true))
            cgContext.drawPDFPage(page)
        }
    }
}
