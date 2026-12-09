import SwiftUI

/// The menu bar dropdown: what dictation is doing (or the hotkey it waits
/// for), the latest results, Settings… and Quit.
struct MenuBarContentView: View {
    @ObservedObject var controller: DictationController
    @ObservedObject private var settings = AppSettings.shared
    @ObservedObject private var permissions = Permissions.shared
    @ObservedObject private var history = History.shared
    @ObservedObject private var supervisor = HostSupervisor.shared
    @Environment(\.openWindow) private var openWindow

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
                    openWindow(id: "onboarding")
                    NSApp.activate(ignoringOtherApps: true)
                }
                .foregroundStyle(.orange)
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
                MenuRow(title: tr("Settings…", "设置…")) {
                    openWindow(id: "settings")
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

    /// When idle, a row per hotkey: an icon and the mode on the left, the
    /// key as a small badge on the right, like a native menu's shortcut
    /// hint. Every other status is one headline line, since it describes
    /// one thing happening.
    @ViewBuilder
    private var statusView: some View {
        switch controller.status {
        case .idle:
            VStack(alignment: .leading, spacing: 6) {
                hotkeyRow(icon: DictationMode.transcribe.iconName, mode: DictationMode.transcribe.label,
                          key: settings.transcribeHotkey.displayName)
                hotkeyRow(icon: DictationMode.translate.iconName, mode: DictationMode.translate.label,
                          key: settings.translateHotkey.displayName)
                hotkeyRow(icon: DictationMode.respond.iconName, mode: DictationMode.respond.label,
                          key: settings.respondHotkey.displayName)
                hotkeyRow(icon: DictationMode.summarize.iconName, mode: DictationMode.summarize.label,
                          key: settings.summaryHotkey.displayName)
            }
        case .listening:
            Text(tr("Listening… (tap the hotkey again to stop)", "正在聆听…（再按一次热键可停止）"))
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

    private func hotkeyRow(icon: String, mode: String, key: String) -> some View {
        HStack(spacing: 8) {
            Image(systemName: icon)
                .foregroundStyle(.secondary)
                .frame(width: 18)
            Text(mode)
                .font(.callout)
            Spacer()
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
                        .fill(isHovering ? Color.primary.opacity(0.08) : Color.clear)
                )
                .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .onHover { isHovering = $0 }
    }
}
