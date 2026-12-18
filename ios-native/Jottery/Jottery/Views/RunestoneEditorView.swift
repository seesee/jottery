import SwiftUI
import UIKit
import Runestone
import TreeSitterBashRunestone
import TreeSitterCSSRunestone
import TreeSitterHTMLRunestone
import TreeSitterJavaScriptRunestone
import TreeSitterJSONRunestone
import TreeSitterMarkdownRunestone
import TreeSitterMarkdownInlineRunestone
import TreeSitterPythonRunestone
import TreeSitterSQLRunestone
import TreeSitterTypeScriptRunestone

// MARK: - Runestone Editor (UIViewRepresentable)

/// Wraps Runestone's UIKit `TextView` in SwiftUI with tree-sitter syntax highlighting.
struct RunestoneEditorView: UIViewRepresentable {
    @Binding var text: String
    var syntaxLanguage: String
    var wordWrap: Bool
    var isEditable: Bool
    var fontSize: CGFloat
    var cursor: EditorCursor?
    var onPasteAttachment: (() -> Void)?
    @Environment(\.colorScheme) private var colorScheme

    init(
        text: Binding<String>,
        syntaxLanguage: String = "markdown",
        wordWrap: Bool = true,
        isEditable: Bool = true,
        fontSize: CGFloat = EditorTheme.defaultFontSize,
        cursor: EditorCursor? = nil,
        onPasteAttachment: (() -> Void)? = nil
    ) {
        _text = text
        self.syntaxLanguage = syntaxLanguage
        self.wordWrap = wordWrap
        self.isEditable = isEditable
        self.fontSize = fontSize
        self.cursor = cursor
        self.onPasteAttachment = onPasteAttachment
    }

    func makeCoordinator() -> Coordinator {
        Coordinator(text: $text)
    }

    func makeUIView(context: Context) -> EditorTextView {
        let textView = EditorTextView()
        textView.editorDelegate = context.coordinator
        cursor?.attach(textView)
        textView.showLineNumbers = true
        textView.isLineWrappingEnabled = wordWrap
        // Not until the note's text is in it: see Coordinator.hasLoadedText.
        textView.isEditable = false
        textView.autocorrectionType = .no
        textView.autocapitalizationType = .none
        textView.smartDashesType = .no
        textView.smartQuotesType = .no
        textView.smartInsertDeleteType = .no
        textView.showPageGuide = false
        textView.showTabs = false
        textView.showSpaces = false
        textView.showLineBreaks = false
        textView.characterPairs = Self.characterPairs
        textView.keyboardDismissMode = .interactive
        textView.contentInset = UIEdgeInsets(top: 4, left: 0, bottom: 4, right: 0)

        // Find and replace
        textView.isFindInteractionEnabled = true

        textView.backgroundColor = colorScheme == .dark ? .systemBackground : .systemBackground

        // Don't call applyState here — Runestone's setState doesn't
        // render reliably before the view is in the window hierarchy.
        // updateUIView will handle the initial state application.

        return textView
    }

    func updateUIView(_ textView: EditorTextView, context: Context) {
        let isDark = colorScheme == .dark
        let languageChanged = context.coordinator.currentLanguage != syntaxLanguage
        let themeChanged = context.coordinator.currentIsDark != isDark
        let fontSizeChanged = context.coordinator.currentFontSize != fontSize
        let textChanged = textView.text != text && !context.coordinator.isEditing

        if languageChanged || themeChanged || fontSizeChanged || textChanged {
            let theme = EditorTheme(isDark: isDark, fontSize: fontSize)
            context.coordinator.currentFontSize = fontSize
            textView.backgroundColor = isDark ? .systemBackground : .systemBackground

            // Only re-apply full state if language, theme, or font size changed, or external text change
            if languageChanged || themeChanged || fontSizeChanged {
                // Preserve cursor position across re-parse
                let selectedRange = textView.selectedRange
                let currentText = textChanged ? text : textView.text

                // Update coordinator tracking immediately to prevent re-entry
                context.coordinator.currentLanguage = syntaxLanguage
                context.coordinator.currentIsDark = isDark

                if textView.window != nil {
                    // View is in the hierarchy — apply state synchronously
                    applyState(to: textView, text: currentText, theme: theme)
                    context.coordinator.hasLoadedText = true
                    if selectedRange.location + selectedRange.length <= currentText.utf16.count {
                        textView.selectedRange = selectedRange
                    }
                } else {
                    // View isn't in the hierarchy yet — defer to next run loop
                    // so Runestone can render once it has a window
                    let coordinator = context.coordinator
                    DispatchQueue.main.async {
                        self.applyState(to: textView, text: currentText, theme: theme)
                        if selectedRange.location + selectedRange.length <= currentText.utf16.count {
                            textView.selectedRange = selectedRange
                        }
                        coordinator.hasLoadedText = true
                        textView.isEditable = coordinator.wantsEditable
                    }
                }
            } else if textChanged {
                applyState(to: textView, theme: theme)
                context.coordinator.hasLoadedText = true
            }
        }

        context.coordinator.wantsEditable = isEditable
        textView.isEditable = isEditable && context.coordinator.hasLoadedText
        textView.isLineWrappingEnabled = wordWrap
        textView.onPasteAttachment = onPasteAttachment
        EditorFormattingBar.install(on: textView, showsFormatting: syntaxLanguage == "markdown")
    }

    // MARK: - State Application

    private func applyState(to textView: TextView, text: String? = nil, theme: EditorTheme? = nil) {
        let resolvedText = text ?? self.text
        let resolvedTheme = theme ?? EditorTheme(isDark: colorScheme == .dark)

        let state: TextViewState
        if let language = Self.treeSitterLanguage(for: syntaxLanguage) {
            state = TextViewState(
                text: resolvedText,
                theme: resolvedTheme,
                language: language,
                languageProvider: Self.languageProvider
            )
        } else {
            state = TextViewState(text: resolvedText, theme: resolvedTheme)
        }
        textView.setState(state)
    }

    // MARK: - Language Provider

    /// Resolves injected language names (e.g. `markdown_inline` inside markdown,
    /// `css`/`javascript` inside HTML) to their tree-sitter grammars.
    private static let languageProvider = LanguageProvider()

    private class LanguageProvider: TreeSitterLanguageProvider {
        func treeSitterLanguage(named name: String) -> TreeSitterLanguage? {
            switch name {
            case "markdown_inline":  return .markdownInline
            case "markdown":         return .markdown
            case "javascript":       return .javaScript
            case "typescript":       return .typeScript
            case "python":           return .python
            case "json":             return .json
            case "html":             return .html
            case "css":              return .css
            case "bash", "sh":       return .bash
            case "sql":              return .sql
            default:                 return nil
            }
        }
    }

    // MARK: - Language Mapping

    static func treeSitterLanguage(for name: String) -> TreeSitterLanguage? {
        switch name {
        case "markdown":   return .markdown
        case "javascript": return .javaScript
        case "typescript": return .typeScript
        case "python":     return .python
        case "perl":       return nil    // Perl grammar crashes Runestone's RedBlackTree
        case "json":       return .json
        case "xml":        return .html  // closest available grammar
        case "css":        return .css
        case "bash":       return .bash
        case "sql":        return .sql
        case "plain":      return nil
        default:           return nil
        }
    }

    // MARK: - Character Pairs

    private struct Pair: CharacterPair {
        let leading: String
        let trailing: String
    }

    static let characterPairs: [CharacterPair] = [
        Pair(leading: "(", trailing: ")"),
        Pair(leading: "[", trailing: "]"),
        Pair(leading: "{", trailing: "}"),
        Pair(leading: "\"", trailing: "\""),
        Pair(leading: "'", trailing: "'"),
        Pair(leading: "`", trailing: "`"),
    ]

    // MARK: - Coordinator

    class Coordinator: NSObject, @preconcurrency TextViewDelegate {
        var text: Binding<String>
        var isEditing = false
        var currentLanguage: String = ""
        var currentIsDark: Bool = false
        var currentFontSize: CGFloat = 0
        /// Whether the note's text has been put into the text view. The first state
        /// is applied a turn of the run loop after the view is made, when it has no
        /// window yet. Until then the view is empty: it takes no input, and nothing
        /// in it is written back, or a few characters could replace the whole note.
        var hasLoadedText = false
        /// What `isEditable` should be once the text has loaded.
        var wantsEditable = false
        private var endEditingWorkItem: DispatchWorkItem?
        private var isExpandingCommand = false

        init(text: Binding<String>) {
            self.text = text
        }

        @MainActor
        func textViewDidBeginEditing(_ textView: TextView) {
            endEditingWorkItem?.cancel()
            isEditing = true
        }

        @MainActor
        func textViewDidEndEditing(_ textView: TextView) {
            // Delay clearing isEditing to allow dictation's final text
            // replacement to land without triggering a re-entrant setState.
            endEditingWorkItem?.cancel()
            let item = DispatchWorkItem { [weak self] in
                self?.isEditing = false
            }
            endEditingWorkItem = item
            DispatchQueue.main.asyncAfter(deadline: .now() + 0.5, execute: item)
        }

        @MainActor
        func textViewDidChange(_ textView: TextView) {
            guard hasLoadedText else { return }
            text.wrappedValue = textView.text
        }

        /// `/now` and the rest turn into what they stand for when a space or a new
        /// line follows them, as on the web. Text marked by an input method is left
        /// alone, because a space there picks a word.
        @MainActor
        func textView(_ textView: TextView, shouldChangeTextIn range: NSRange, replacementText typed: String) -> Bool {
            guard !isExpandingCommand, textView.isEditable, range.length == 0, textView.markedTextRange == nil,
                  QuickCommands.endsCommand(typed) else { return true }
            let start = max(0, range.location - QuickCommands.lookBehind)
            guard let before = textView.text(in: NSRange(location: start, length: range.location - start)),
                  let command = QuickCommands.match(before: before) else { return true }

            isExpandingCommand = true
            defer { isExpandingCommand = false }
            let length = command.trigger.utf16.count
            // Runestone's about to apply `typed` at a location this moves, so it's
            // told not to, and `typed` goes in here. As typing, so a new line indents.
            textView.undoManager?.endUndoGrouping()
            textView.replace(NSRange(location: range.location - length, length: length), withText: command.expansion())
            textView.insertText(typed)
            textView.undoManager?.endUndoGrouping()
            return false
        }
    }
}
