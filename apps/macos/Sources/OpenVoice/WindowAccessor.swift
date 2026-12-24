import SwiftUI

/// Reaches a SwiftUI view's backing NSWindow, for the handful of things
/// SwiftUI doesn't expose itself (the window's title, registering with
/// KnownWindows). `viewDidMoveToWindow` fires exactly when AppKit
/// attaches (or detaches, window == nil then) the view to a window — unlike
/// a one-shot `DispatchQueue.main.async` in `makeNSView`, it doesn't depend
/// on the view already being attached at that moment, so it still runs even
/// when SwiftUI inserts the view a layout pass or two later.
struct WindowAccessor: NSViewRepresentable {
    let configure: (NSWindow) -> Void

    func makeNSView(context: Context) -> NSView {
        let view = ConfiguringView()
        view.configure = configure
        return view
    }

    func updateNSView(_ nsView: NSView, context: Context) {}

    private final class ConfiguringView: NSView {
        var configure: ((NSWindow) -> Void)?
        override func viewDidMoveToWindow() {
            super.viewDidMoveToWindow()
            if let window { configure?(window) }
        }
    }
}

/// What the walkthrough needs to know about OpenVoice's other windows, and
/// they about it. The "settings" and "permissions" scenes register their
/// windows here via WindowAccessor; AgentChat and TranslateLog create theirs
/// themselves and expose them.
@MainActor
final class KnownWindows: ObservableObject {
    static let shared = KnownWindows()
    /// The walkthrough's stage while it is open, else nil.
    @Published var walkthrough: OnboardingStage?
    weak var settings: NSWindow?
    weak var permissionsCheck: NSWindow?
    private init() {}

    func kind(of window: NSWindow) -> OnboardingRules.OtherWindow? {
        if window === settings { return .settings }
        if window === permissionsCheck { return .permissionsCheck }
        if window === AgentChat.shared.visibleWindow || window === TalkChat.shared.visibleWindow { return .agent }
        if window === TranslateLog.shared.visibleWindow { return .translate }
        return nil
    }
}
