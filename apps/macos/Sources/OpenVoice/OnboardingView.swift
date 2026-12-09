import SwiftUI

/// Shown automatically on first launch (see OpenVoiceApp's MenuBarIcon),
/// and again from Settings → Permissions in case one is revoked later.
/// Checks every second while open, so granting a permission in System
/// Settings and coming back updates the dots; Input Monitoring only after
/// OpenVoice reopens, which it offers.
struct OnboardingView: View {
    @ObservedObject private var permissions = Permissions.shared
    @ObservedObject private var settings = AppSettings.shared
    @Environment(\.dismissWindow) private var dismissWindow

    var body: some View {
        VStack(alignment: .leading, spacing: 16) {
            Text(tr("Welcome to OpenVoice", "欢迎使用 OpenVoice"))
                .font(.title2).bold()
            Text(tr("Three permissions are needed: to hear you, to detect the hotkey anywhere, and to paste the transcribed text at your cursor. If OpenVoice isn't in a list in System Settings, drag its icon from here into the list.",
                    "需要三项权限：听到你说话、在任何位置检测热键、把识别出的文字粘贴到光标位置。如果系统设置的列表里没有 OpenVoice，把这里的图标拖进列表即可。"))
                .font(.callout)
                .foregroundStyle(.secondary)

            PermissionRow(
                title: tr("Microphone", "麦克风"),
                detail: tr("Records what you say after you tap the hotkey.", "按一下热键后录制你说的话。"),
                granted: permissions.microphone,
                action: permissions.requestMicrophone
            )
            PermissionRow(
                title: tr("Input Monitoring", "输入监控"),
                detail: tr("Lets the app notice when the hotkey is pressed, system-wide.", "让应用能在系统范围内检测到热键被按下。"),
                granted: permissions.inputMonitoring,
                action: permissions.requestInputMonitoring,
                draggable: true
            )
            if !permissions.inputMonitoring && permissions.inputMonitoringRequested {
                HStack {
                    Text(tr("Turned it on in System Settings? OpenVoice has to reopen before macOS lets it use Input Monitoring.",
                            "已经在系统设置里打开了？OpenVoice 需要重新打开，macOS 才会让它使用输入监控。"))
                        .font(.caption)
                        .foregroundStyle(.orange)
                    Spacer()
                    Button(tr("Reopen OpenVoice", "重新打开 OpenVoice"), action: permissions.reopen)
                }
                .padding(.leading, 22)
            }
            PermissionRow(
                title: tr("Accessibility", "辅助功能"),
                detail: tr("Lets the app paste the result at your cursor.", "让应用能把结果粘贴到光标所在位置。"),
                granted: permissions.accessibility,
                action: permissions.requestAccessibility,
                draggable: true
            )

            HStack {
                Spacer()
                Button(permissions.allGranted ? tr("Done", "完成") : tr("Continue without granting", "暂不授权，继续")) {
                    settings.hasCompletedOnboarding = true
                    dismissWindow(id: "onboarding")
                }
                .keyboardShortcut(.defaultAction)
            }
        }
        .padding(24)
        .frame(width: 460)
        // Closing the window counts as Continue: it doesn't open again at
        // every launch. The menu warns about a missing permission instead.
        .onDisappear { settings.hasCompletedOnboarding = true }
        .task {
            while !Task.isCancelled {
                permissions.refresh()
                try? await Task.sleep(for: .seconds(1))
            }
        }
    }
}

private struct PermissionRow: View {
    let title: String
    let detail: String
    let granted: Bool
    let action: () -> Void
    /// Offers the app's icon to drag into the list System Settings shows, which is easier than finding the app
    /// with its + button. Only from a packaged app: `swift run` has no bundle to drag.
    var draggable = false

    var body: some View {
        HStack(spacing: 12) {
            Circle()
                .fill(granted ? Color.green : Color.red)
                .frame(width: 10, height: 10)

            VStack(alignment: .leading, spacing: 2) {
                Text(title).bold()
                Text(detail)
                    .font(.caption)
                    .foregroundStyle(.secondary)
            }

            Spacer()

            if granted {
                Image(systemName: "checkmark.circle.fill")
                    .foregroundStyle(.green)
            } else {
                if draggable && Bundle.main.bundleURL.pathExtension == "app" {
                    Image(nsImage: NSWorkspace.shared.icon(forFile: Bundle.main.bundlePath))
                        .resizable()
                        .frame(width: 28, height: 28)
                        .onDrag { NSItemProvider(contentsOf: Bundle.main.bundleURL) ?? NSItemProvider() }
                        .help(tr("Drag into the list in System Settings", "拖到系统设置的列表中"))
                }
                Button(tr("Allow", "允许"), action: action)
            }
        }
    }
}
