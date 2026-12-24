import SwiftUI

/// The menu bar dropdown: what dictation is doing (or the hotkey it waits
/// for), the latest results, Settings… and Quit.
struct MenuBarContentView: View {
    @ObservedObject var controller: DictationController
    @ObservedObject private var settings = AppSettings.shared
    @ObservedObject private var permissions = Permissions.shared
    @ObservedObject private var history = History.shared
    @ObservedObject private var supervisor = HostSupervisor.shared
    @ObservedObject private var windows = KnownWindows.shared
    @Environment(\.openWindow) private var openWindow

    private func blocked(_ window: OnboardingRules.OtherWindow) -> Bool {
        OnboardingRules.blocks(window, during: windows.walkthrough)
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 0) {
            VStack(alignment: .leading, spacing: 6) {
                Text("OpenVoice")
                    .font(.subheadline.bold())
                    .foregroundStyle(.secondary)

                statusView
                if supervisor.loadingModels {
                    Label(tr("Loading the models… Dictation works once they're ready.",
                             "正在加载模型…加载完成后即可听写。"), systemImage: "hourglass")
                        .font(.callout)
                        .foregroundStyle(.secondary)
                        .fixedSize(horizontal: false, vertical: true)
                }
            }
            .padding([.horizontal, .top])
            .padding(.bottom, 8)

            // A permission missing or revoked would otherwise leave the
            // hotkey or the paste doing nothing, with no hint why.
            if !permissions.missing.isEmpty {
                Divider()
                MenuRow(title: "⚠︎ " + tr("Missing permission: ", "缺少权限：") + permissions.missing.joined(separator: ", ")) {
                    openWindow(id: "permissions")
                    NSApp.activate(ignoringOtherApps: true)
                }
                .foregroundStyle(.orange)
                .disabled(blocked(.permissionsCheck))
            }

            // History can grow long and the popover has a fixed size: without
            // a ScrollView and a capped height, a long "Recent" list pushes
            // Settings/Quit past the popover's edge, where they are clipped.
            if !history.entries.isEmpty {
                Divider()
                ScrollView {
                    VStack(alignment: .leading, spacing: 10) {
                        Text(tr("Recent", "最近记录"))
                            .font(.caption)
                            .foregroundStyle(.secondary)
                        ForEach(history.entries.prefix(5)) { entry in
                            VStack(alignment: .leading, spacing: 2) {
                                Text(entry.text)
                                    .font(.caption)
                                    .fixedSize(horizontal: false, vertical: true)
                                if let output = entry.output, !output.isEmpty {
                                    Text("→ \(output)")
                                        .font(.caption)
                                        .foregroundStyle(.secondary)
                                        .fixedSize(horizontal: false, vertical: true)
                                }
                            }
                        }
                    }
                    .frame(maxWidth: .infinity, alignment: .leading)
                    .padding(.horizontal)
                    .padding(.vertical, 8)
                }
                .frame(maxHeight: 180)
            }

            Divider()

            // Plain, full-width rows instead of default bordered Buttons:
            // "Settings…" and "Quit OpenVoice" are different lengths, so
            // bordered buttons hugging their own text came out as two
            // differently-sized pills that didn't line up with each other.
            VStack(alignment: .leading, spacing: 0) {
                MenuRow(title: tr("Translate Window", "翻译窗口")) {
                    TranslateLog.shared.show()
                }
                .disabled(blocked(.translate))
                MenuRow(title: tr("Agent Window", "Agent 窗口")) {
                    AgentChat.shared.open()
                }
                .disabled(blocked(.agent))
                if settings.agentTalk {
                    MenuRow(title: tr("Talk Window", "对话窗口")) {
                        TalkChat.shared.open()
                    }
                    .disabled(blocked(.agent))
                }
                MenuRow(title: tr("Settings…", "设置…")) {
                    openWindow(id: "settings")
                    NSApp.activate(ignoringOtherApps: true)
                }
                .disabled(blocked(.settings))
                MenuRow(title: tr("Getting Started…", "新手指南…")) {
                    NotificationCenter.default.post(name: AppDelegate.gettingStarted, object: nil)
                }
                MenuRow(title: tr("About OpenVoice", "关于 OpenVoice")) {
                    // CFBundleVersion is the same number as the short version's "N"
                    // (both come from the commit count), so the panel's usual "(N)"
                    // after it would just repeat it; an empty .version hides that.
                    NSApp.orderFrontStandardAboutPanel(options: [
                        .applicationVersion: AppSettings.appVersion,
                        .version: "",
                    ])
                    NSApp.activate(ignoringOtherApps: true)
                }
                MenuRow(title: tr("Quit OpenVoice", "退出 OpenVoice")) {
                    NSApplication.shared.terminate(nil)
                }
            }
            .padding(.vertical, 6)
        }
        .frame(width: 320)
        .onAppear { permissions.refresh() }
    }

    /// When idle, a row per mode: an icon and the mode on the left, the
    /// hotkey as a small badge on the right, like a native menu's shortcut
    /// hint. Clicking a row starts that mode, as its hotkey does. Every other
    /// status is one headline line, since it describes one thing happening.
    @ViewBuilder
    private var statusView: some View {
        switch controller.status {
        case .idle:
            VStack(alignment: .leading, spacing: 0) {
                modeRow(.transcribe, key: settings.transcribeHotkey.displayName)
                modeRow(.translate, key: settings.translateHotkey.displayName)
                modeRow(.respond, key: settings.respondHotkey.displayName)
                modeRow(.summarize, key: settings.summaryHotkey.displayName)
            }
        case .listening:
            Text(settings.useHotkeys ? tr("Listening… (tap the hotkey again to stop)", "正在聆听…（再按一次热键可停止）")
                                     : tr("Listening… (Stop on the card, or Esc)", "正在聆听…（点卡片上的“停止”或按 Esc）"))
                .font(.headline)
                .fixedSize(horizontal: false, vertical: true)
        case .finishing:
            Text(tr("Transcribing…", "正在识别…"))
                .font(.headline)
        case .error(let message):
            Text(tr("Error: ", "出错：") + message)
                .font(.headline)
                .fixedSize(horizontal: false, vertical: true)
                .foregroundStyle(.red)
        }
    }

    private func modeRow(_ mode: DictationMode, key: String) -> some View {
        ModeRow(icon: mode.iconName, title: mode.label, key: settings.useHotkeys ? key : nil) {
            Self.leaveMenu { controller.toggle(mode) }
        }
    }

    /// Closes the dropdown and gives focus back to the app the user was in
    /// (`PreviousApp`), then runs `action`. The dropdown doesn't close by
    /// itself on a click (`.menuBarExtraStyle(.window)`), and the paste goes
    /// to the frontmost app. Only deactivating OpenVoice let macOS pick the
    /// next app, often Finder, which has no text field to paste into.
    /// `action` waits until that app is frontmost, for at most half a second.
    private static func leaveMenu(then action: @escaping @MainActor () -> Void) {
        NSApp.keyWindow?.close()
        let previous = PreviousApp.shared.app
        if let previous, !previous.isTerminated {
            NSApp.yieldActivation(to: previous)
            previous.activate()
        } else {
            NSApp.deactivate()
        }
        Task { @MainActor in
            for _ in 0..<10 {
                try? await Task.sleep(for: .milliseconds(50))
                let front = NSWorkspace.shared.frontmostApplication
                if let previous, front?.processIdentifier == previous.processIdentifier { break }
                if previous == nil, front?.processIdentifier != ProcessInfo.processInfo.processIdentifier { break }
            }
            action()
        }
    }
}

/// A clickable row in the dropdown's status area: an icon, a title and, on
/// the right, its hotkey as a small badge. Styled like `MenuRow` (and, like
/// it, with the padding, background and contentShape inside the label, so
/// the row takes clicks in the popover).
private struct ModeRow: View {
    let icon: String
    let title: String
    let key: String?
    let action: () -> Void
    @State private var isHovering = false

    var body: some View {
        Button(action: action) {
            HStack(spacing: 8) {
                Image(systemName: icon)
                    .foregroundStyle(.secondary)
                    .frame(width: 18)
                Text(title)
                    .font(.callout)
                Spacer()
                if let key {
                    Text(key)
                        .font(.caption)
                        .foregroundStyle(.secondary)
                        .lineLimit(1)
                        .padding(.horizontal, 6)
                        .padding(.vertical, 2)
                        .background(
                            RoundedRectangle(cornerRadius: 4, style: .continuous)
                                .fill(Color.primary.opacity(0.08))
                        )
                }
            }
            // The hover highlight reaches 6 pt past the icon and the badge;
            // the negative padding below keeps them where they were.
            .padding(.horizontal, 6)
            .padding(.vertical, 4)
            .background(
                RoundedRectangle(cornerRadius: 5, style: .continuous)
                    .fill(isHovering ? Color.primary.opacity(0.08) : Color.clear)
            )
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .padding(.horizontal, -6)
        .onHover { isHovering = $0 }
    }
}

/// A full-width, flat menu-item-style row, so every row lines up with its
/// neighbors whatever the length of its title.
///
/// The padding, background and contentShape live inside the Button's
/// label: chained on after .buttonStyle(.plain), they took the clicks
/// inside the MenuBarExtra popover and the row didn't respond at all.
private struct MenuRow: View {
    let title: String
    let action: () -> Void
    @State private var isHovering = false
    @Environment(\.isEnabled) private var isEnabled

    var body: some View {
        Button(action: action) {
            Text(title)
                .frame(maxWidth: .infinity, alignment: .leading)
                // Matches the header's default .padding(.horizontal), so
                // every row's text starts at the same left edge.
                .padding(.horizontal)
                .padding(.vertical, 6)
                .background(
                    RoundedRectangle(cornerRadius: 5, style: .continuous)
                        .fill(isHovering && isEnabled ? Color.primary.opacity(0.08) : Color.clear)
                )
                .contentShape(Rectangle())
                .opacity(isEnabled ? 1 : 0.35)
        }
        .buttonStyle(.plain)
        .onHover { isHovering = $0 }
    }
}
