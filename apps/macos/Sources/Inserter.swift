import AppKit
import ApplicationServices

/// Puts text at the cursor of the app that was frontmost when recording started.
/// paste: clipboard + Cmd-V, then the previous clipboard is put back (how Voxt inserts; robust with input methods).
/// type: Unicode key events in chunks, for apps where pasting is unwanted.
enum InsertMode: String { case paste, type }

enum Inserter {
    /// Key events carrying a Unicode string are widely reported to deliver at most ~20 UTF-16 units each.
    static let chunkLimit = 20

    static func insert(_ text: String, into pid: pid_t, mode: InsertMode) {
        guard !text.isEmpty else { return }
        switch mode {
        case .type: type(text, pid)
        case .paste: paste(text, pid)
        }
    }

    /// Splits into chunks of at most `limit` UTF-16 units without cutting a character (emoji, surrogate pairs) in half.
    static func chunks(_ text: String, limit: Int = chunkLimit) -> [String] {
        var out: [String] = [], current = ""
        for ch in text {
            if current.utf16.count + ch.utf16.count > limit, !current.isEmpty { out.append(current); current = "" }
            current.append(ch)
        }
        if !current.isEmpty { out.append(current) }
        return out
    }

    private static func type(_ text: String, _ pid: pid_t) {
        for chunk in chunks(text) {
            let units = Array(chunk.utf16)
            for down in [true, false] {
                guard let e = CGEvent(keyboardEventSource: nil, virtualKey: 0, keyDown: down) else { return }
                e.flags = []
                e.keyboardSetUnicodeString(stringLength: units.count, unicodeString: units)
                e.postToPid(pid)
            }
            usleep(8_000) // let the target app consume each chunk in order
        }
    }

    private static func paste(_ text: String, _ pid: pid_t) {
        let board = NSPasteboard.general
        let saved = board.pasteboardItems?.map { item -> NSPasteboardItem in
            let copy = NSPasteboardItem()
            for t in item.types { if let d = item.data(forType: t) { copy.setData(d, forType: t) } }
            return copy
        } ?? []
        board.clearContents()
        board.setString(text, forType: .string)
        let ours = board.changeCount
        let v: CGKeyCode = 9 // kVK_ANSI_V
        for down in [true, false] {
            guard let e = CGEvent(keyboardEventSource: nil, virtualKey: v, keyDown: down) else { return }
            e.flags = .maskCommand
            e.postToPid(pid)
        }
        // Restore the user's clipboard once the paste has been read, unless something else wrote to it meanwhile.
        DispatchQueue.main.asyncAfter(deadline: .now() + 0.5) {
            guard board.changeCount == ours else { return }
            board.clearContents()
            if !saved.isEmpty { board.writeObjects(saved) }
        }
    }
}
