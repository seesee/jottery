import Foundation

extension L {

    // MARK: - Drawing notes (the web's `drawingNote.*`, word for word)

    static var drawingNew: String { String(localized: "drawingNote.new") }
    static var drawingTypeName: String { String(localized: "drawingNote.typeName") }
    static var drawingCannotConvert: String { String(localized: "drawingNote.cannotConvert") }
    static var drawingOtherText: String { String(localized: "drawingNote.otherText") }
    /// For a note whose type can't be changed.
    static var drawingOtherTextReadOnly: String { String(localized: "drawingNote.otherTextReadOnly") }
    static var drawingName: String { String(localized: "drawingNote.name") }
    static var drawingNameNotSaved: String { String(localized: "drawingNote.nameNotSaved") }

    static var drawingNoPages: String { String(localized: "drawingNote.noPages") }
    static func drawingPageCount(_ count: Int) -> String { String(localized: "drawingNote.pageCount \(count)") }
    static func drawingPageOf(_ number: Int, _ total: Int) -> String {
        String(localized: "drawingNote.pageOf \(number) \(total)")
    }
    static func drawingPageLabel(_ number: Int) -> String { String(localized: "drawingNote.pageLabel \(number)") }
    static func drawingDefaultTitle(_ date: String) -> String { String(localized: "drawingNote.defaultTitle \(date)") }

    static var drawingAddPage: String { String(localized: "drawingNote.addPage") }
    static var drawingDeletePage: String { String(localized: "drawingNote.deletePage") }
    static var drawingDeletePageTitle: String { String(localized: "drawingNote.deletePageTitle") }
    static var drawingDeletePageMessage: String { String(localized: "drawingNote.deletePageMessage") }
    static var drawingMovePageUp: String { String(localized: "drawingNote.movePageUp") }
    static var drawingMovePageDown: String { String(localized: "drawingNote.movePageDown") }
    static var drawingRenamePage: String { String(localized: "drawingNote.renamePage") }
    static var drawingPreviousPage: String { String(localized: "drawingNote.previousPage") }
    static var drawingNextPage: String { String(localized: "drawingNote.nextPage") }
}
