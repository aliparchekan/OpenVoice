import AppKit

/// Where dictated text will go, sent as `options.context` so the host can
/// pick the clean-up style (docs/reference.md, "App-aware styles"): the
/// focused app's bundle id, and `field_kind: search` when a search field has
/// focus. Read when a session starts, for the whole session.
enum AppContext {
    @MainActor static func current() -> [String: String] {
        let front = NSWorkspace.shared.frontmostApplication
        let subrole = front.flatMap { TextInjector.focused(kAXSubroleAttribute, of: $0.processIdentifier) }
        return fields(bundleID: front?.bundleIdentifier, subrole: subrole)
    }


    /// `text`, unless it is blank or longer than the host's 8000 code points.
    nonisolated static func selection(_ text: String?) -> String? {
        guard let text, !text.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty,
              text.unicodeScalars.count <= 8000 else { return nil }
        return text
    }

    nonisolated static func fields(bundleID: String?, subrole: String?) -> [String: String] {
        // In OpenVoice's own window there is no target app to describe.
        guard let bundleID, bundleID != "dev.openvoice.app" else { return [:] }
        var fields = ["app_id": bundleID]
        if subrole == "AXSearchField" { fields["field_kind"] = "search" }
        return fields
    }
}

/// Text selected in another app when Agent started, for Agent to work on:
/// where it is, so the answer can replace it when the user clicks Replace.
struct SelectionTarget {
    let app: NSRunningApplication
    let element: AXUIElement
    let text: String

    /// The focused app's selection, if there is one the host takes (`AppContext.selection(_:)`).
    @MainActor static func current() -> SelectionTarget? {
        guard let app = NSWorkspace.shared.frontmostApplication, app.bundleIdentifier != "dev.openvoice.app",
              let element = TextInjector.focusedElement(of: app.processIdentifier),
              let text = AppContext.selection(TextInjector.string(kAXSelectedTextAttribute, of: element)) else { return nil }
        return SelectionTarget(app: app, element: element, text: text)
    }

    enum Outcome: Equatable {
        case replaced
        /// Copied instead, and why.
        case copied(String)
    }

    /// Puts `answer` in place of the selection, only while the same field
    /// still has the same text selected: through Accessibility, or else by
    /// pasting into the app once it is in front again. Otherwise `answer` is
    /// copied, and the selection is left alone.
    @MainActor func replace(with answer: String, injector: TextInjector) async -> Outcome {
        guard TextInjector.string(kAXSelectedTextAttribute, of: element) == text else { return copy(answer) }
        // Some apps report success and change nothing: then the old text is still selected.
        if AXUIElementSetAttributeValue(element, kAXSelectedTextAttribute as CFString, answer as CFString) == .success,
           TextInjector.string(kAXSelectedTextAttribute, of: element) != text || answer == text {
            return .replaced
        }
        app.activate()
        try? await Task.sleep(for: .milliseconds(200))  // until the app is in front again
        guard NSWorkspace.shared.frontmostApplication == app,
              TextInjector.focused(kAXSelectedTextAttribute, of: app.processIdentifier) == text,
              injector.paste(answer) else { return copy(answer) }
        return .replaced
    }

    @MainActor private func copy(_ answer: String) -> Outcome {
        NSPasteboard.general.clearContents()
        NSPasteboard.general.setString(answer, forType: .string)
        return .copied(tr("The selection changed, so the answer was copied instead.", "选中的文字已改变，所以答案已复制。"))
    }
}
