import SwiftUI

/// OpenVoice lives in the menu bar. Packaged as an .app it has no Dock icon
/// (LSUIElement); run with `swift run`, macOS still shows one.
@main
struct OpenVoiceApp: App {
    @NSApplicationDelegateAdaptor(AppDelegate.self) private var appDelegate
    @StateObject private var controller = DictationController()
    @ObservedObject private var supervisor = HostSupervisor.shared

    init() {
        HostSupervisor.shared.start()
        PreviousApp.shared.start()
    }

    var body: some Scene {
        MenuBarExtra {
            MenuBarContentView(controller: controller)
        } label: {
            MenuBarIcon(symbol: statusSymbol, controller: controller)
        }
        .menuBarExtraStyle(.window)

        Window("OpenVoice", id: "settings") {
            MainWindowView()
        }

        Window(tr("OpenVoice — Getting Started", "OpenVoice — 新手指南"), id: "onboarding") {
            OnboardingView()
        }

        Window(tr("OpenVoice — Permissions", "OpenVoice — 权限"), id: "permissions") {
            PermissionsCheckView()
        }
    }

    private var statusSymbol: String {
        switch controller.status {
        case .idle: return supervisor.loadingModels ? "hourglass" : "mic"
        case .listening: return "mic.fill"
        case .finishing: return "waveform"
        case .error: return "exclamationmark.triangle"
        }
    }
}

/// Opening the app again while it runs (Finder, Spotlight, Launchpad) shows the
/// walkthrough if it isn't finished: with no Dock icon, nothing else would show.
final class AppDelegate: NSObject, NSApplicationDelegate {
    static let reopened = Notification.Name("OpenVoiceReopened")
    /// The menu's Getting Started… row.
    static let gettingStarted = Notification.Name("OpenVoiceGettingStarted")

    func applicationShouldHandleReopen(_ sender: NSApplication, hasVisibleWindows: Bool) -> Bool {
        NotificationCenter.default.post(name: Self.reopened, object: nil)
        return true
    }
}

/// The menu bar icon. Unlike the dropdown's content, which is built only
/// when clicked, it is drawn at launch: the one reliable place to open the
/// permissions walkthrough on first launch.
private struct MenuBarIcon: View {
    let symbol: String
    let controller: DictationController
    @Environment(\.openWindow) private var openWindow

    var body: some View {
        Image(systemName: symbol)
            .task { await showWalkthrough(.launch) }
            .onReceive(NotificationCenter.default.publisher(for: AppDelegate.reopened)) { _ in
                Task { await showWalkthrough(.reopen) }
            }
            .onReceive(NotificationCenter.default.publisher(for: AppDelegate.gettingStarted)) { _ in
                Task { await showWalkthrough(.menu) }
            }
    }

    /// Dictating, or an Agent or Translate session the walkthrough would hide.
    private var recording: Bool {
        let agent = AgentChat.shared
        return controller.status == .listening || controller.status == .finishing
            || agent.isListening || agent.isThinking || agent.isAsking || agent.pendingAction != nil
            || TranslateLog.shared.isListening || TalkChat.shared.isLive
    }

    /// Opens the walkthrough in front, as OnboardingRules.opening says.
    private func showWalkthrough(_ request: OnboardingRules.Request) async {
        func opening() -> OnboardingRules.Opening {
            OnboardingRules.opening(request, completed: AppSettings.shared.hasCompletedOnboarding,
                                    recording: recording)
        }
        while opening() == .afterRecording { try? await Task.sleep(for: .milliseconds(300)) }
        guard opening() == .now else { return }
        // openWindow can silently no-op if the other Window scenes
        // haven't finished registering yet, a race this view's .task
        // (run as soon as the menu bar icon itself appears) can lose
        // on a fast relaunch, e.g. right after reopen(). Retry until
        // the window actually shows up.
        var onboardingWindow: NSWindow?
        for _ in 0..<20 {
            openWindow(id: "onboarding")
            onboardingWindow = NSApp.windows.first(where: { $0.identifier?.rawValue == "onboarding" })
            if onboardingWindow != nil { break }
            try? await Task.sleep(for: .milliseconds(100))
        }
        NSApp.activate(ignoringOtherApps: true)
        // Existing in NSApp.windows isn't the same as being on screen:
        // for this accessory-policy (no Dock icon) app, activate()
        // doesn't take effect synchronously, and makeKeyAndOrderFront
        // silently no-ops while the app isn't active yet — the window
        // is created but never actually composited, invisible with no
        // error. orderFrontRegardless() is the AppKit call documented
        // to show a window regardless of the app's active state.
        onboardingWindow?.orderFrontRegardless()
        onboardingWindow?.makeKey()
    }
}
