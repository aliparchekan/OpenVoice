import SwiftUI

/// Shown automatically on first launch (see OpenVoiceApp's MenuBarIcon),
/// and again from Settings → Permissions in case one is revoked later.
/// Checks every second while open, so granting a permission in System
/// Settings and coming back updates the dots; Input Monitoring only after
/// OpenVoice reopens, which it offers. Continue then shows Get started:
/// the models to download, the hotkeys, and a box to try dictation in.
struct OnboardingView: View {
    @ObservedObject private var permissions = Permissions.shared
    @ObservedObject private var settings = AppSettings.shared
    @Environment(\.dismissWindow) private var dismissWindow
    @State private var gettingStarted = false

    var body: some View {
        Group {
            if gettingStarted {
                GetStartedView(back: { gettingStarted = false }, done: finish)
            } else {
                permissionsStep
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

    private func finish() {
        settings.hasCompletedOnboarding = true
        dismissWindow(id: "onboarding")
    }

    private var permissionsStep: some View {
        VStack(alignment: .leading, spacing: 16) {
            Text(tr("Welcome to OpenVoice", "欢迎使用 OpenVoice"))
                .font(.title2).bold()
            Text(tr("Three permissions are needed: to hear you, to detect the hotkey anywhere, and to paste the transcribed text at your cursor. If OpenVoice isn't in a list in System Settings, drag its icon into the list: Allow shows it in a small window in front of System Settings. macOS then asks for your password and adds OpenVoice a few seconds later.",
                    "需要三项权限：听到你说话、在任何位置检测热键、把识别出的文字粘贴到光标位置。如果系统设置的列表里没有 OpenVoice，把它的图标拖进列表即可：点“允许”后，图标会显示在系统设置前面的小窗口里。macOS 会先要求输入密码，几秒后才把 OpenVoice 加进去。"))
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
                Button(permissions.allGranted ? tr("Continue", "继续") : tr("Continue without granting", "暂不授权，继续")) {
                    gettingStarted = true
                }
                .keyboardShortcut(.defaultAction)
            }
        }
    }
}

/// After the permissions: download the two models, learn the hotkeys, and dictate once into a box here.
private struct GetStartedView: View {
    let back: () -> Void
    let done: () -> Void
    @ObservedObject private var supervisor = HostSupervisor.shared
    @ObservedObject private var settings = AppSettings.shared
    @State private var tryIt = ""

    var body: some View {
        VStack(alignment: .leading, spacing: 16) {
            Text(tr("Get started", "开始使用"))
                .font(.title2).bold()

            step(1, tr("Download the models. They run on this Mac, and what you say stays on it.",
                       "下载模型。它们在本机运行，你说的话不会离开这台 Mac。"))
            ModelDownloadRow(service: .asr, name: tr("Speech model", "语音模型"), detail: "Qwen3-ASR 1.7B · 4.7 GB")
            ModelDownloadRow(service: .llm, name: tr("Text model", "文本模型"),
                             detail: tr("Qwen3 4B · 2.3 GB · cleans up, translates and answers", "Qwen3 4B · 2.3 GB · 清理、翻译和回答"))
            Text(tr("Each loads as soon as it is downloaded, and at every launch (up to a minute). Other models: Model tab.",
                    "每个模型下载完就会加载，之后每次启动也会加载（最多一分钟）。其他模型见“模型”标签页。"))
                .font(.caption)
                .foregroundStyle(.secondary)

            step(2, settings.useHotkeys
                 ? tr("Tap a key in any app, speak, and tap it again (or press Esc) to stop:", "在任何应用中按一下按键，说话，再按一下（或按 Esc）停止：")
                 : tr("Hotkeys are off: start a mode from the menu bar icon.", "热键已关闭：从菜单栏图标开始各模式。"))
            Grid(alignment: .leading, horizontalSpacing: 12, verticalSpacing: 6) {
                mode(settings.transcribeHotkey, DictationMode.transcribe.label,
                     tr("pastes what you say at the cursor", "把你说的话粘贴到光标处"))
                mode(settings.translateHotkey, DictationMode.translate.label,
                     tr("pastes it translated (Settings → Translation)", "翻译后粘贴（设置 → 翻译）"))
                mode(settings.respondHotkey, DictationMode.respond.label,
                     tr("answers in the Agent window, pasting nothing", "在 Agent 窗口中回答，不粘贴"))
            }
            .padding(.leading, 22)

            step(3, settings.useHotkeys
                 ? tr("Try it: click in the box, tap \(settings.transcribeHotkey.displayName), say a sentence, then tap it again.",
                      "试一试：点一下下面的框，按一下 \(settings.transcribeHotkey.displayName)，说一句话，再按一下。")
                 : tr("Try it: click in the box, choose Transcribe in the menu bar, and say a sentence.",
                      "试一试：点一下下面的框，在菜单栏中选择“转写”，然后说一句话。"))
            TextEditor(text: $tryIt)
                .font(.body)
                .frame(height: 60)
                .overlay(RoundedRectangle(cornerRadius: 4).stroke(.separator))
                .padding(.leading, 22)

            HStack {
                Button(tr("Back", "返回"), action: back)
                Spacer()
                Button(tr("Done", "完成"), action: done)
                    .keyboardShortcut(.defaultAction)
            }
        }
    }

    private func step(_ number: Int, _ text: String) -> some View {
        HStack(alignment: .firstTextBaseline, spacing: 8) {
            Text("\(number).").bold().frame(width: 14, alignment: .trailing)
            Text(text)
        }
    }

    private func mode(_ key: HotkeyOption, _ name: String, _ what: String) -> some View {
        GridRow {
            Text(key.displayName).bold()
            Text(name + ": " + what).foregroundStyle(.secondary)
        }
        .font(.callout)
    }
}

/// A model to download: Download, its progress, Loading or Ready.
private struct ModelDownloadRow: View {
    let service: HostSupervisor.Service
    let name: String
    let detail: String
    @ObservedObject private var supervisor = HostSupervisor.shared

    var body: some View {
        VStack(alignment: .leading, spacing: 4) {
            HStack {
                VStack(alignment: .leading, spacing: 2) {
                    Text(name)
                    Text(detail).font(.caption).foregroundStyle(.secondary)
                }
                Spacer()
                switch supervisor.states[service] {
                case .downloading:
                    Button(tr("Cancel", "取消")) { supervisor.cancelDownload(service) }
                case .failed where supervisor.canDownload(service):
                    Button(tr("Try Again", "重试")) { supervisor.download(service) }
                case _ where supervisor.canDownload(service):
                    Button(tr("Download", "下载")) { supervisor.download(service) }
                case .starting:
                    Text(tr("Loading…", "加载中…")).font(.caption).foregroundStyle(.secondary)
                case .running, .external:
                    Label(tr("Ready", "已就绪"), systemImage: "checkmark.circle.fill")
                        .font(.caption)
                        .foregroundStyle(.green)
                default:
                    EmptyView()
                }
            }
            if supervisor.states[service] == .downloading {
                let transfer = supervisor.downloads[service] ?? .init()
                if transfer.total > 0 {
                    ProgressView(value: Double(transfer.done), total: Double(transfer.total))
                } else {
                    ProgressView().progressViewStyle(.linear)
                }
            } else if case .failed(let why) = supervisor.states[service] {
                Text(why).font(.caption).foregroundStyle(.red)
            }
        }
        .padding(.leading, 22)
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
                    AppIconDragSource()
                        .frame(width: 28, height: 28)
                        .help(tr("Drag into the list in System Settings. macOS asks for your password, then adds OpenVoice.",
                                 "拖到系统设置的列表中。macOS 会要求输入密码，然后加入 OpenVoice。"))
                }
                Button(tr("Allow", "允许"), action: action)
            }
        }
    }
}
