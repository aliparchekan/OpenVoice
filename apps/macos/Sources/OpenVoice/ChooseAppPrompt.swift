import AppKit
import SwiftUI

/// Offers to add an app OpenVoice couldn't paste into because the user didn't pick it under Choose Apps
/// (macOS 27.3): once per app until OpenVoice is reopened, and never again after Don't show again.
@MainActor
enum ChooseAppPrompt {
    nonisolated static let hiddenKey = "hideChooseAppPrompt"
    private static var offered: Set<String> = []
    private static var panel: NSPanel?

    static func offer(_ app: NSRunningApplication) {
        let id = app.bundleIdentifier ?? String(app.processIdentifier)
        guard firstOffer(of: id) else { return }
        panel?.close()
        // Doesn't take the keyboard from the app in front, where the user is about to press ⌘V.
        let panel = NSPanel(contentRect: .zero, styleMask: [.titled, .closable, .utilityWindow, .nonactivatingPanel],
                            backing: .buffered, defer: false)
        panel.title = "OpenVoice"
        panel.level = .floating
        panel.hidesOnDeactivate = false
        panel.becomesKeyOnlyIfNeeded = true
        panel.isReleasedWhenClosed = false
        panel.collectionBehavior = [.canJoinAllSpaces, .fullScreenAuxiliary]  // also over a full-screen app
        let content = NSHostingView(rootView: ChooseAppView(app: app.localizedName ?? id, icon: app.icon) { [weak panel] in panel?.close() })
        panel.contentView = content
        panel.setContentSize(content.fittingSize)
        if let screen = NSScreen.main?.visibleFrame {  // the one with the app being typed into
            panel.setFrameOrigin(NSPoint(x: screen.midX - panel.frame.width / 2, y: screen.midY - panel.frame.height / 2))
        }
        panel.orderFrontRegardless()
        self.panel = panel
    }

    /// True the first time for each app, unless the user chose Don't show again.
    static func firstOffer(of app: String, defaults: UserDefaults = .standard) -> Bool {
        !defaults.bool(forKey: hiddenKey) && offered.insert(app).inserted
    }
}

private struct ChooseAppView: View {
    let app: String
    let icon: NSImage?
    let close: () -> Void
    @AppStorage(ChooseAppPrompt.hiddenKey) private var hidden = false

    var body: some View {
        VStack(alignment: .leading, spacing: 12) {
            HStack(alignment: .top, spacing: 12) {
                if let icon { Image(nsImage: icon).resizable().frame(width: 40, height: 40).accessibilityHidden(true) }
                VStack(alignment: .leading, spacing: 4) {
                    Text(tr("Let OpenVoice paste into \(app)?", "让 OpenVoice 向 \(app) 粘贴文字？")).font(.headline)
                    Text(tr("\(app) isn't one of the apps you chose for OpenVoice, so your words were copied: press ⌘V to paste them. Add \(app) in System Settings to have them pasted for you.",
                            "\(app) 不在你为 OpenVoice 选取的 App 中，所以你说的内容已复制：按 ⌘V 即可粘贴。在系统设置中加入 \(app)，以后就会自动粘贴。"))
                        .foregroundStyle(.secondary)
                        .fixedSize(horizontal: false, vertical: true)
                }
            }
            HStack {
                Toggle(tr("Don't show again", "不再显示"), isOn: $hidden)
                Spacer()
                Button(tr("Not Now", "以后再说"), action: close)
                Button(tr("Open System Settings", "打开系统设置")) {
                    close()
                    Permissions.shared.addApp(app)
                }
                .buttonStyle(.borderedProminent)
            }
        }
        .padding(16)
        .frame(width: 440)
    }
}
