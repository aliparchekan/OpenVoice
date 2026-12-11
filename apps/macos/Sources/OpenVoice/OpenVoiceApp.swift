import SwiftUI

/// OpenVoice lives in the menu bar. Packaged as an .app it has no Dock icon
/// (LSUIElement); run with `swift run`, macOS still shows one.
@main
struct OpenVoiceApp: App {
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
            MenuBarIcon(symbol: statusSymbol)
        }
        .menuBarExtraStyle(.window)

        Window("OpenVoice", id: "settings") {
            MainWindowView()
        }

        Window(tr("Welcome to OpenVoice", "欢迎使用 OpenVoice"), id: "onboarding") {
            OnboardingView()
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

/// The menu bar icon. Unlike the dropdown's content, which is built only
/// when clicked, it is drawn at launch: the one reliable place to open the
/// permissions walkthrough on first launch.
private struct MenuBarIcon: View {
    let symbol: String
    @Environment(\.openWindow) private var openWindow

    var body: some View {
        Image(systemName: symbol)
            .task {
                if !AppSettings.shared.hasCompletedOnboarding {
                    openWindow(id: "onboarding")
                    NSApp.activate(ignoringOtherApps: true)
                }
            }
    }
}
