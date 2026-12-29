import Foundation

extension L {

    // MARK: - Drawings (the web's `ink.*`, word for word)

    static var inkInsert: String { String(localized: "ink.insert") }
    static var inkEdit: String { String(localized: "ink.edit") }
    static var inkSaving: String { String(localized: "ink.saving") }
    static var inkClose: String { String(localized: "ink.close") }
    static var inkCancel: String { String(localized: "ink.cancel") }

    static var inkNewer: String { String(localized: "ink.newer") }
    static var inkOnlyPicture: String { String(localized: "ink.onlyPicture") }
    static var inkTooDetailed: String { String(localized: "ink.tooDetailed") }
    static var inkNotSynced: String { String(localized: "ink.notSynced") }

    static var inkTooLarge: String { String(localized: "ink.tooLarge") }
    static var inkSaveFailed: String { String(localized: "ink.saveFailed") }
    static var inkNoteChanged: String { String(localized: "ink.noteChanged") }
    static var inkRevertFailed: String { String(localized: "ink.revertFailed") }
    static var inkKeptSeparate: String { String(localized: "ink.keptSeparate") }
    static var inkKeptInNewNote: String { String(localized: "ink.keptInNewNote") }
    static var inkLostOnLock: String { String(localized: "ink.lostOnLock") }

    static var inkDiscardTitle: String { String(localized: "ink.discardTitle") }
    static var inkDiscardMessage: String { String(localized: "ink.discardMessage") }
    static var inkDiscardConfirm: String { String(localized: "ink.discardConfirm") }
    static var inkKeepDrawing: String { String(localized: "ink.keepDrawing") }
    static var inkRemoveTitle: String { String(localized: "ink.removeTitle") }
    static var inkRemoveMessage: String { String(localized: "ink.removeMessage") }
    static var inkRemoveConfirm: String { String(localized: "ink.removeConfirm") }
    static var inkRestoreTitle: String { String(localized: "ink.restoreTitle") }
    static var inkRestoreMessage: String { String(localized: "ink.restoreMessage") }
    static var inkRestoreConfirm: String { String(localized: "ink.restoreConfirm") }
    static var inkKeepSaved: String { String(localized: "ink.keepSaved") }

    /// The words of the drawing page's toolbar, by the names the page knows them by.
    static var inkPageLabels: [String: String] {
        let names = [
            "pen", "pencil", "shade", "eraser", "areaEraser", "lasso", "line", "arrow", "rectangle", "ellipse",
            "shapes", "colour", "customColour", "width", "opacity", "paper", "plain", "ruled", "grid", "dots",
            "undo", "redo", "fingerDraws", "fit", "zoomIn", "zoomOut", "duplicate", "deleteSelection", "done",
            "cancel", "drawingFull", "pageEdge", "style", "more", "hue", "saturationBrightness", "saturation",
            "brightness", "canvasLabel",
            "colourNames.black", "colourNames.grey", "colourNames.red", "colourNames.orange",
            "colourNames.yellow", "colourNames.green", "colourNames.blue", "colourNames.purple",
        ]
        return Dictionary(uniqueKeysWithValues: names.map {
            ($0, Bundle.main.localizedString(forKey: "ink.\($0)", value: nil, table: nil))
        })
    }
}
