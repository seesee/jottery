import Foundation

/// A drawing as a file: a PNG that carries its strokes (docs/ink-format.md). Only
/// the drawing page reads and writes the strokes. Here it's bytes with a name.
enum DrawingFile {

    static let mimeType = "image/png"

    /// `MAX_DRAWING_BYTES` in `ink/`, which the page keeps to. Checked again
    /// before storing, as what a page says isn't to be trusted.
    static let maxBytes = 2_500_000

    /// The page takes anything longer for a plain picture, so it needn't be sent.
    static let maxBytesToOpen = 8 * maxBytes

    enum Refusal: Error, Equatable {
        case tooLarge
        case notAPicture
    }

    /// Whether an attachment is named as a drawing. Only the page can say that it is one.
    static func isDrawing(_ ref: AttachmentRef) -> Bool {
        isDrawing(ref.filename)
    }

    static func isDrawing(_ filename: String) -> Bool {
        filename.lowercased().hasSuffix(".ink.png")
    }

    /// `Drawing YYYY-MM-DD.ink.png`, by the user's own day. The year is the Gregorian
    /// one whatever calendar the device uses, as on the web.
    static func newName(on date: Date, calendar: Calendar) -> String {
        var gregorian = Calendar(identifier: .gregorian)
        gregorian.timeZone = calendar.timeZone
        let day = gregorian.dateComponents([.year, .month, .day], from: date)
        return String(format: "Drawing %04d-%02d-%02d.ink.png", day.year ?? 0, day.month ?? 0, day.day ?? 0)
    }

    /// A drawing with nothing on it: a plain page, as the drawing page itself saves one. Its
    /// name doesn't end in png, as Xcode may drop the ink of a picture it makes smaller.
    static func blank() throws -> Data {
        guard let url = Bundle.main.url(forResource: "BlankDrawing", withExtension: "ink") else {
            throw CocoaError(.fileNoSuchFile)
        }
        return try Data(contentsOf: url)
    }

    /// The attachment with this id in whatever case, though the exact one if there are both.
    static func attachment(_ id: String, in listed: [AttachmentRef]) -> AttachmentRef? {
        listed.first { $0.id == id } ?? listed.first { $0.id.lowercased() == id.lowercased() }
    }

    static func check(_ data: Data) throws {
        guard data.count <= maxBytes else { throw Refusal.tooLarge }
        guard data.starts(with: [0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A]) else { throw Refusal.notAPicture }
    }

    /// The file a page sent as base64. Its length is looked at first, so that a
    /// huge one isn't decoded.
    static func decode(_ base64: String) throws -> Data {
        guard base64.utf8.count <= (maxBytes + 2) / 3 * 4 else { throw Refusal.tooLarge }
        guard let data = Data(base64Encoded: base64) else { throw Refusal.notAPicture }
        try check(data)
        return data
    }
}
