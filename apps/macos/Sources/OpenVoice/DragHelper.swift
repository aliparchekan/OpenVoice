import AppKit
import SwiftUI

/// The app's icon, dragged as the app's file URL, the way Finder drags an app:
/// what the lists in Privacy & Security accept.
struct AppIconDragSource: NSViewRepresentable {
    var size: CGFloat = 28

    func makeNSView(context: Context) -> DragView { DragView() }
    func updateNSView(_ view: DragView, context: Context) {}

    final class DragView: NSImageView, NSDraggingSource {
        init() {
            super.init(frame: .zero)
            image = NSWorkspace.shared.icon(forFile: Bundle.main.bundlePath)
            imageScaling = .scaleProportionallyUpOrDown
        }

        required init?(coder: NSCoder) { fatalError("not used from a nib") }

        override func mouseDown(with event: NSEvent) {
            let item = NSDraggingItem(pasteboardWriter: Bundle.main.bundleURL as NSURL)
            item.setDraggingFrame(bounds, contents: image)
            // System Settings takes the drop only after the password prompt, so the drag ends as refused:
            // sliding back would look as if OpenVoice wasn't added.
            beginDraggingSession(with: [item], event: event, source: self)
                .animatesToStartingPositionsOnCancelOrFail = false
        }

        func draggingSession(_ session: NSDraggingSession,
                             sourceOperationMaskFor context: NSDraggingContext) -> NSDragOperation {
            [.copy, .link, .generic]
        }
    }
}

/// How to add OpenVoice to a privacy list, by macOS version.
@MainActor
enum PermissionGuide {
    enum List { case accessibility, inputMonitoring }

    /// From macOS 27.3 the lists take no dropped app (#294), and adding OpenVoice to Accessibility asks which apps
    /// it may control: "Choose Apps", or control of all apps (#287, support.apple.com/en-us/149699).
    static func choosesApps(_ version: OperatingSystemVersion = ProcessInfo.processInfo.operatingSystemVersion) -> Bool {
        (version.majorVersion, version.minorVersion) >= (27, 3)
    }

    static func title(_ list: List) -> String {
        list == .accessibility ? tr("Accessibility", "辅助功能") : tr("Input Monitoring", "输入监控")
    }

    static func steps(_ list: List, choosesApps: Bool = choosesApps()) -> String {
        let title = title(list)
        guard choosesApps else {
            return tr("Drag OpenVoice into the \(title) list, then switch it on. macOS asks for your password and adds it a few seconds later.",
                      "把 OpenVoice 拖进「\(title)」列表，然后打开开关。macOS 会要求输入密码，几秒后加入。")
        }
        if list == .inputMonitoring {
            return tr("Click + under the \(title) list, choose OpenVoice in Applications, and enter your password. Then switch it on.",
                      "点击「\(title)」列表下方的 +，在“应用程序”中选择 OpenVoice，然后输入密码，再打开开关。")
        }
        // 27.3 lists apps that control others as System & App Protection Override; Privacy_Accessibility opens it.
        return tr("Click + under the System & App Protection Override list, choose OpenVoice in Applications, and enter your password. Then click Choose Apps and add the apps you want OpenVoice to paste into, each set to At Any Time. In other apps, what you say is copied instead.",
                  "点击「系统与App保护覆盖」列表下方的 +，在“应用程序”中选择 OpenVoice，然后输入密码。接着点击“选取App”，加入你想让 OpenVoice 粘贴文字的 App，并都设为“随时”。在其他 App 中，你说的内容会改为复制。")
    }

    /// How to add one more app once OpenVoice is in the list.
    static func adding(_ app: String) -> String {
        tr("Click ⓘ next to OpenVoice in the System & App Protection Override list, add \(app), set it to At Any Time, then click Done.",
           "在「系统与App保护覆盖」列表中点击 OpenVoice 旁的 ⓘ，加入 \(app)，设为“随时”，然后点击“完成”。")
    }
}

/// A small window that stays in front of System Settings while it shows a
/// privacy list, with the steps to add OpenVoice to it: before macOS 27.3,
/// the icon to drag into it and an arrow pointing up at the list. Closes
/// itself once the permission is granted.
@MainActor
enum DragHelper {
    private static var panel: NSPanel?

    static func show(_ list: PermissionGuide.List, granted: KeyPath<Permissions, Bool>) {
        // `swift run` has no bundle to drag.
        guard Bundle.main.bundleURL.pathExtension == "app" else { return }
        show { close in DragHelperView(list: list, granted: granted, close: close) }
    }

    /// With the steps to add `app` to the ones OpenVoice may control; the user closes it.
    static func showAdding(_ app: String) {
        show { _ in HelperSteps(text: PermissionGuide.adding(app)).padding(16) }
    }

    private static func show(_ view: (@escaping () -> Void) -> some View) {
        panel?.close()
        let panel = NSPanel(contentRect: .zero, styleMask: [.titled, .closable, .utilityWindow, .nonactivatingPanel],
                            backing: .buffered, defer: false)
        panel.title = "OpenVoice"
        panel.level = .floating
        panel.hidesOnDeactivate = false  // System Settings becomes the active app
        panel.isReleasedWhenClosed = false
        panel.collectionBehavior = [.canJoinAllSpaces, .fullScreenAuxiliary]
        let content = NSHostingView(rootView: view { [weak panel] in panel?.close() })
        panel.contentView = content
        panel.setContentSize(content.fittingSize)
        if let screen = NSScreen.main?.visibleFrame {
            panel.setFrameOrigin(NSPoint(x: screen.midX - panel.frame.width / 2, y: screen.minY + 40))
        }
        panel.orderFrontRegardless()
        self.panel = panel
        follow(panel)
    }

    /// Keeps the window just below System Settings' window, where its arrow points up at the list, following it
    /// when it opens a moment later or is moved. Stops once the window closes.
    private static func follow(_ panel: NSPanel) {
        Task { @MainActor in
            var last: CGRect?
            while panel.isVisible, panel === self.panel {
                // Moved only when System Settings moves, so the user can drag it aside.
                if let settings = settingsWindow(), settings != last, let primary = NSScreen.screens.first?.frame,
                   let screen = (NSScreen.screens.first { $0.frame.intersects(flipped(settings, primary)) } ?? NSScreen.main)?.visibleFrame {
                    let origin = below(settings, size: panel.frame.size, primary: primary, screen: screen)
                    if origin != panel.frame.origin { panel.setFrameOrigin(origin) }
                    last = settings
                }
                try? await Task.sleep(for: .milliseconds(300))
            }
        }
    }

    /// System Settings' largest window, in window-server coordinates (from the top of the main screen).
    private static func settingsWindow() -> CGRect? {
        guard let app = NSRunningApplication.runningApplications(withBundleIdentifier: "com.apple.systempreferences").first,
              let windows = CGWindowListCopyWindowInfo([.optionOnScreenOnly, .excludeDesktopElements], kCGNullWindowID) as? [[String: Any]]
        else { return nil }
        return windows
            .filter { $0[kCGWindowOwnerPID as String] as? pid_t == app.processIdentifier && $0[kCGWindowLayer as String] as? Int == 0 }
            .compactMap { ($0[kCGWindowBounds as String] as? NSDictionary).flatMap { CGRect(dictionaryRepresentation: $0) } }
            .max { $0.width * $0.height < $1.width * $1.height }
    }

    /// A window-server rectangle in AppKit coordinates, which count from the bottom of the main screen.
    static func flipped(_ rect: CGRect, _ primary: CGRect) -> CGRect {
        CGRect(x: rect.minX, y: primary.maxY - rect.maxY, width: rect.width, height: rect.height)
    }

    /// Where a window of `size` goes: centred just below `settings`, kept inside `screen`.
    static func below(_ settings: CGRect, size: CGSize, primary: CGRect, screen: CGRect) -> NSPoint {
        let frame = flipped(settings, primary)
        let x = min(max(frame.midX - size.width / 2, screen.minX), screen.maxX - size.width)
        let y = min(max(frame.minY - 8 - size.height, screen.minY), screen.maxY - size.height)
        return NSPoint(x: x, y: y)
    }
}

private struct DragHelperView: View {
    let list: PermissionGuide.List
    let granted: KeyPath<Permissions, Bool>
    let close: () -> Void
    @ObservedObject private var permissions = Permissions.shared

    var body: some View {
        HStack(spacing: 14) {
            if !PermissionGuide.choosesApps() {
                AppIconDragSource().frame(width: 48, height: 48)
            }
            HelperSteps(text: PermissionGuide.steps(list))
        }
        .padding(16)
        .onChange(of: permissions[keyPath: granted]) { _, now in if now { close() } }
    }
}

/// The arrow pointing up at the list, and what to do there.
private struct HelperSteps: View {
    let text: String
    @State private var up = false

    var body: some View {
        HStack(spacing: 14) {
            Image(systemName: "arrow.up")
                .font(.title)
                .foregroundStyle(.tint)
                .offset(y: up ? -8 : 0)
                .animation(.easeInOut(duration: 0.6).repeatForever(), value: up)
                .onAppear { up = true }
            Text(text)
                .frame(width: 260, alignment: .leading)
                .fixedSize(horizontal: false, vertical: true)
        }
    }
}
