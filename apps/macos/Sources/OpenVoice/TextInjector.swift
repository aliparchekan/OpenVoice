import AppKit
import Carbon.HIToolbox
import os

/// Puts text at the cursor of whatever app is focused: copies it to the
/// clipboard and posts ⌘V, then puts back what the clipboard held. Posting
/// key events needs Accessibility permission; without it macOS drops them.
///
/// Both writes stay on this Mac (no Universal Clipboard) and are marked
/// transient, so clipboard-history apps skip them (nspasteboard.org).
@MainActor
final class TextInjector {
    private let log = Logger(subsystem: "dev.openvoice.app", category: "paste")
    /// What the clipboard held before a run of pastes, put back a second
    /// after the last one.
    private var saved: [NSPasteboardItem] = []
    /// The clipboard's changeCount right after our last paste, while its
    /// restore is pending.
    private var pastedChangeCount: Int?
    private var restore: Task<Void, Never>?
    private static let transient = NSPasteboard.PasteboardType("org.nspasteboard.TransientType")

    /// Pastes `text` at the cursor and returns true. When there is nowhere to
    /// paste (see `pastes(into:focusedRole:)`), leaves `fallback` (or `text`)
    /// on the clipboard instead, for the user to paste, and returns false.
    /// `deleting` characters before the cursor are deleted first (Delete key).
    func paste(_ text: String, deleting: Int = 0, fallback: String? = nil) -> Bool {
        if !AXIsProcessTrusted() {
            log.warning("Not trusted for Accessibility: macOS will drop the ⌘V")
        }
        let pasteboard = NSPasteboard.general
        let front = NSWorkspace.shared.frontmostApplication
        guard Self.pastes(into: front?.bundleIdentifier, focusedRole: front.flatMap { Self.focused(kAXRoleAttribute, of: $0.processIdentifier) }) else {
            restore?.cancel()  // shortcut: a restore still pending from a paste just before is dropped with it
            restore = nil
            pastedChangeCount = nil
            saved = []
            Self.copyInstead(fallback ?? text, to: pasteboard)
            return false
        }
        // A sentence pasted before the last one's restore finds our own text
        // on the clipboard: keep what was there before the first.
        if pasteboard.changeCount != pastedChangeCount {
            saved = Self.contents(of: pasteboard)
        }
        restore?.cancel()
        pasteboard.prepareForNewContents(with: .currentHostOnly)
        pasteboard.setString(text, forType: .string)
        pasteboard.setData(Data(), forType: Self.transient)
        let ours = pasteboard.changeCount
        pastedChangeCount = ours
        for _ in 0..<deleting { post(CGKeyCode(kVK_Delete)) }
        post(CGKeyCode(kVK_ANSI_V), flags: .maskCommand)

        // Restore after the target app has read the clipboard, unless
        // something else was copied in the meantime.
        restore = Task { [weak self] in
            try? await Task.sleep(for: .seconds(1))
            guard !Task.isCancelled, let self else { return }
            pastedChangeCount = nil
            let previous = saved
            saved = []
            guard pasteboard.changeCount == ours else { return }
            pasteboard.prepareForNewContents(with: .currentHostOnly)
            // An empty clipboard is put back empty.
            if let first = previous.first {
                first.setData(Data(), forType: Self.transient)
                pasteboard.writeObjects(previous)
            }
        }
        return true
    }

    /// Leaves `text` on the clipboard for the user to paste, kept on this Mac (no Universal Clipboard).
    static func copyInstead(_ text: String, to pasteboard: NSPasteboard) {
        pasteboard.prepareForNewContents(with: .currentHostOnly)
        pasteboard.setString(text, forType: .string)
    }

    /// Everything the pasteboard holds, ready to be written back: every
    /// item with all its types (text, rich text, images, files…), copied out
    /// first, since the items stop being readable once the pasteboard is
    /// cleared. Plus the types only the pasteboard as a whole lists, which go
    /// with the first item: Finder's own reference to copied files is one,
    /// and without it Finder pastes the files' names as a text clipping.
    private static func contents(of pasteboard: NSPasteboard) -> [NSPasteboardItem] {
        let items: [NSPasteboardItem] = (pasteboard.pasteboardItems ?? []).map { item in
            let copy = NSPasteboardItem()
            for type in item.types {
                if let data = item.data(forType: type) { copy.setData(data, forType: type) }
            }
            return copy
        }
        if let first = items.first {
            let known = Set(items.flatMap(\.types))
            // dyn.* and CorePasteboardFlavorType names are the system's own
            // translations of the other types; it makes them again.
            for type in pasteboard.types ?? [] where !known.contains(type)
                && !type.rawValue.hasPrefix("dyn.") && !type.rawValue.hasPrefix("CorePasteboardFlavorType") {
                if let data = pasteboard.data(forType: type) { first.setData(data, forType: type) }
            }
        }
        return items
    }

    /// Whether ⌘V into this app puts the text somewhere. Not in Finder (the
    /// desktop is Finder) unless a text field has focus, such as a file name
    /// being edited: Finder saves pasted text as a clipping file on the Desktop.
    nonisolated static func pastes(into bundleID: String?, focusedRole: String?) -> Bool {
        bundleID != "com.apple.finder" || ["AXTextField", "AXTextArea", "AXComboBox"].contains(focusedRole)
    }

    /// An Accessibility attribute (its role, its subrole) of the focused
    /// element in the app, if it says.
    static func focused(_ attribute: String, of pid: pid_t) -> String? {
        focusedElement(of: pid).flatMap { string(attribute, of: $0) }
    }

    /// The app's focused element, if it says.
    static func focusedElement(of pid: pid_t) -> AXUIElement? {
        let app = AXUIElementCreateApplication(pid)
        // On the main thread: a hung app would otherwise block us for the default timeout, several seconds.
        AXUIElementSetMessagingTimeout(app, 0.25)
        var focused: CFTypeRef?
        guard AXUIElementCopyAttributeValue(app, kAXFocusedUIElementAttribute as CFString, &focused) == .success,
              let focused else { return nil }
        let element = focused as! AXUIElement
        AXUIElementSetMessagingTimeout(element, 0.25)
        return element
    }

    static func string(_ attribute: String, of element: AXUIElement) -> String? {
        var value: CFTypeRef?
        AXUIElementCopyAttributeValue(element, attribute as CFString, &value)
        return value as? String
    }

    private func post(_ key: CGKeyCode, flags: CGEventFlags = []) {
        let source = CGEventSource(stateID: .combinedSessionState)
        for down in [true, false] {
            let event = CGEvent(keyboardEventSource: source, virtualKey: key, keyDown: down)
            event?.flags = flags
            event?.post(tap: .cghidEventTap)
        }
    }
}

/// Where the user was typing when dictation started: the app and its
/// focused element, so a draft confirmed later goes there or nowhere.
struct InsertTarget {
    let pid: pid_t
    let element: AXUIElement?

    @MainActor static func current() -> InsertTarget? {
        guard let app = NSWorkspace.shared.frontmostApplication else { return nil }
        return InsertTarget(pid: app.processIdentifier, element: TextInjector.focusedElement(of: app.processIdentifier))
    }

    /// Whether the same app and the same element have focus now.
    @MainActor var hasFocus: Bool {
        guard NSWorkspace.shared.frontmostApplication?.processIdentifier == pid else { return false }
        switch (element, TextInjector.focusedElement(of: pid)) {
        case (nil, nil): return true
        case let (start?, now?): return CFEqual(start, now)
        default: return false
        }
    }
}
