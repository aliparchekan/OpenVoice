import Carbon.HIToolbox
import SwiftUI

/// The settings. Every change applies at once: the hotkey right away, the
/// rest from the next dictation session.
struct SettingsView: View {
    @ObservedObject private var settings = AppSettings.shared
    @ObservedObject private var supervisor = HostSupervisor.shared
    @Environment(\.openWindow) private var openWindow

    var body: some View {
        Form {
            Section(tr("Hotkeys", "热键")) {
                Toggle(tr("Use hotkeys", "使用热键"), isOn: $settings.useHotkeys)
                if !settings.useHotkeys {
                    Text(tr("Hotkeys are off: start a mode from the menu bar dropdown, and stop it with Stop on the card (or Esc).",
                            "热键已关闭：从菜单栏下拉菜单开始各模式，用卡片上的“停止”（或 Esc）停止。"))
                        .font(.caption)
                        .foregroundStyle(.secondary)
                }
                HotkeyField(title: tr("Transcribe", "转写"), hotkey: $settings.transcribeHotkey,
                            others: [DictationMode.translate.label: settings.translateHotkey, DictationMode.respond.label: settings.respondHotkey])
                    .disabled(!settings.useHotkeys)
                HotkeyField(title: tr("Translate", "翻译"), hotkey: $settings.translateHotkey,
                            others: [DictationMode.transcribe.label: settings.transcribeHotkey, DictationMode.respond.label: settings.respondHotkey])
                    .disabled(!settings.useHotkeys)
                HotkeyField(title: tr("Agent", "Agent"), hotkey: $settings.respondHotkey,
                            others: [DictationMode.transcribe.label: settings.transcribeHotkey, DictationMode.translate.label: settings.translateHotkey])
                    .disabled(!settings.useHotkeys)
                Text(tr("Tap a key to start listening hands-free — no need to hold it. It keeps transcribing sentence by sentence as you pause between them, until you tap the same key again (or press Esc) to stop. Transcribe pastes what you said, cleaned up unless you turn that off below. Translate always translates it (see below) before pasting. Agent answers what you said instead, in the Agent window, without pasting. To change a hotkey, click it, then tap a modifier key on its own (as above) or press a shortcut such as ⌥Space, ⌃⇧D or F5; Esc cancels. A shortcut needs ⌘, ⌥ or ⌃ unless it is an F key, and the system no longer sends it to the app in front. No two can be the same.",
                        "按一下即可开始免提聆听，不需要按住。只要你停顿换气，它就会自动把刚说的那句识别并粘贴，然后继续听下一句，直到再按一次同一个键（或按 Esc）才停止。转写会粘贴你说的话（默认先做口语清理，可在下方关闭）；翻译会先翻译（见下方目标语言）再粘贴；Agent 会回答你说的内容，显示在 Agent 窗口里，不粘贴。要更改热键，点一下它，然后单独轻按一个修饰键（如上），或按下快捷键，例如 ⌥Space、⌃⇧D 或 F5；按 Esc 取消。快捷键需要包含 ⌘、⌥ 或 ⌃（F 键除外），系统不会再把它发给前台应用。三个热键不能相同。"))
                    .font(.caption)
                    .foregroundStyle(.secondary)
            }

            Section(tr("Transcribe", "转写")) {
                Toggle(tr("Clean up speech", "口语清理"), isOn: $settings.cleanUp)
                Text(tr("Removes fillers (\"um\", \"uh\", \"嗯\"), stutters and repeats, and keeps only what you meant when you correct yourself (\"Tuesday, no, Wednesday\" → \"Wednesday\"). Only a sentence that needs it goes to the text model, about 0.2 s more; the others paste as fast as before. If clean-up fails, the words as recognized are pasted. Off: every word as recognized.",
                        "去掉「嗯」「呃」「um」等语气词、结巴和重复；说错改口时只保留改正后的说法（「周二，不对，周三」→「周三」）。只有需要清理的句子才交给文本模型，多花约 0.2 秒，其他句子照常快速粘贴。清理失败时粘贴识别出的原话。关闭后逐字粘贴识别结果。"))
                    .font(.caption)
                    .foregroundStyle(.secondary)
            }

            Section(tr("Agent", "Agent")) {
                Toggle(tr("Edit selected text", "编辑选中的文字"), isOn: $settings.editSelection)
                Text(tr("With text selected in another app, tap the Agent key and say what to change (\"shorter\", \"more formal\", \"in English\"): the rewrite replaces the selection. The selection goes only to OpenVoice's host on this Mac.",
                        "在其他应用中选中文字后，按 Agent 热键说出要怎么改（“短一点”“正式一些”“翻译成英文”），改写结果会替换选中的文字。选中的文字只发给本机的 OpenVoice 主机。"))
                    .font(.caption)
                    .foregroundStyle(.secondary)
            }

            Section(tr("Translation", "翻译")) {
                Picker(tr("Translate to", "翻译目标语言"), selection: $settings.targetLanguage) {
                    ForEach(LanguagePreset.all, id: \.code) { preset in
                        Text(preset.label).tag(preset.code)
                    }
                }
                Text(tr("The language the Translate hotkey above translates into.",
                        "上方「翻译」热键会把语音翻译成这个语言。"))
                    .font(.caption)
                    .foregroundStyle(.secondary)
            }

            Section(tr("Pause Detection", "停顿检测")) {
                HStack {
                    Text(tr("Cutoff after pause", "停顿截断时长"))
                    Spacer()
                    Text("\(settings.endSilenceMs) ms")
                        .foregroundStyle(.secondary)
                }
                Slider(
                    value: Binding(
                        get: { Double(settings.endSilenceMs) },
                        set: { settings.endSilenceMs = Int($0) }
                    ),
                    in: Double(AppSettings.endSilenceRange.lowerBound)...Double(AppSettings.endSilenceRange.upperBound),
                    step: 50
                )
                Text(tr("How long a pause has to be before the current sentence is considered finished, finalized, and pasted. Shorter feels snappier but risks cutting off slow speakers mid-sentence; longer is more patient but adds latency before pasting. 200–2000 ms (the host's own limit).",
                        "说话停顿超过这个时长，就认为这句话说完了，立即识别并粘贴。设得短响应更快，但说话慢的人容易被提前截断；设得长更耐心等待，但粘贴会慢一点。范围 200–2000 毫秒（host 本身的限制）。"))
                    .font(.caption)
                    .foregroundStyle(.secondary)
            }

            Section(tr("Host", "Host")) {
                host
            }

            Section(tr("Permissions", "权限")) {
                Button(tr("Check system permissions…", "检查系统权限…")) {
                    openWindow(id: "onboarding")
                    NSApp.activate(ignoringOtherApps: true)
                }
                Text(tr("Opens the Microphone / Input Monitoring / Accessibility permission walkthrough.",
                        "打开麦克风 / 输入监控 / 辅助功能权限引导。"))
                    .font(.caption)
                    .foregroundStyle(.secondary)
            }

            Section(tr("Language", "语言")) {
                Picker(tr("App language", "界面语言"), selection: $settings.appLanguage) {
                    ForEach(AppLanguage.allCases) { language in
                        Text(language.displayName).tag(language)
                    }
                }
                Text(tr("Changes every label in this app immediately — not the Mac's system language.",
                        "立即切换本应用所有界面文字，不影响系统语言。"))
                    .font(.caption)
                    .foregroundStyle(.secondary)
            }
        }
        .formStyle(.grouped)
        .frame(minWidth: 480, minHeight: 360)
    }

    /// The host's and its model servers' states, and where their logs are.
    @ViewBuilder private var host: some View {
        if HostSupervisor.bundledHost == nil && supervisor.state == .off {
            Text(tr("This build has no host inside: start one at \(AppSettings.hostURL.absoluteString)",
                    "这个构建没有内置 host：请在 \(AppSettings.hostURL.absoluteString) 启动一个"))
                .foregroundStyle(.orange)
        }
        ForEach(HostSupervisor.Service.allCases) { service in
            if let (text, color) = describe(service, supervisor.states[service] ?? .off) {
                LabeledContent(service.label) {
                    HStack {
                        Text(text).foregroundStyle(color)
                        if FileManager.default.fileExists(atPath: service.logURL.path) {
                            Button(tr("Log", "日志")) { NSWorkspace.shared.open(service.logURL) }
                                .buttonStyle(.link)
                        }
                    }
                }
            }
        }
        Text(tr("Everything runs on this Mac, inside OpenVoice: nothing leaves the device, unless you turn on web lookups in Notes & Tools. A server already running on its port, such as one started with host/workers/start_local.sh, is used instead.",
                "全部在本机运行，内置于 OpenVoice：数据不出设备（除非你在「笔记与工具」中开启网络查询）。如果某个端口上已经有服务在运行（比如用 host/workers/start_local.sh 启动的），就直接使用它。"))
            .font(.caption)
            .foregroundStyle(.secondary)
    }

    /// A state's words and color; nil for one not worth a line.
    private func describe(_ service: HostSupervisor.Service, _ state: HostSupervisor.State) -> (String, Color)? {
        switch state {
        case .notDownloaded where service == .asrFast: (tr("Not installed: Model tab", "未安装：见「模型」标签页"), .orange)
        case .off: nil
        case .starting where service == .host: (tr("Starting…", "正在启动…"), .secondary)
        case .starting: (tr("Loading the model…", "正在加载模型…"), .secondary)
        case .running: (tr("Running", "运行中"), .green)
        case .external: (tr("Already running", "已在运行"), .green)
        case .notDownloaded: (tr("Not downloaded: Model tab", "未下载：见「模型」标签页"), .orange)
        case .downloading: (tr("Downloading…", "正在下载…"), .secondary)
        case .installing: (tr("Installing…", "正在安装…"), .secondary)
        case .failed(let why): (tr("Couldn't start: ", "无法启动：") + why, .red)
        }
    }

}

/// A hotkey to change: click, then tap a modifier key on its own or press a shortcut. Esc cancels.
private struct HotkeyField: View {
    let title: String
    @Binding var hotkey: HotkeyOption
    /// The other modes' hotkeys, by mode name: one key can't start two modes.
    let others: [String: HotkeyOption]
    @State private var monitor: Any?
    /// A modifier key that went down with nothing else held: a tap if it comes up alone.
    @State private var pressed: UInt16?
    @State private var problem: String?

    var body: some View {
        LabeledContent(title) {
            VStack(alignment: .trailing, spacing: 2) {
                Button(monitor == nil ? hotkey.displayName : tr("Tap a modifier or press a shortcut…", "轻按修饰键或按下快捷键…")) {
                    monitor == nil ? record() : stop()
                }
                .monospacedDigit()
                if let problem {
                    Text(problem).font(.caption).foregroundStyle(.red)
                }
            }
        }
        .onDisappear(perform: stop)
    }

    private func record() {
        problem = nil
        HotkeyMonitor.suspended = true
        // Seen before the window handles them, and swallowed: Space doesn't press the button again.
        monitor = NSEvent.addLocalMonitorForEvents(matching: [.keyDown, .flagsChanged]) { event in
            MainActor.assumeIsolated { handle(event) }
            return nil
        }
    }

    private func stop() {
        if let monitor { NSEvent.removeMonitor(monitor) }
        monitor = nil
        pressed = nil
        HotkeyMonitor.suspended = false
    }

    private func handle(_ event: NSEvent) {
        let held = event.modifierFlags.intersection([.shift, .control, .option, .command])
        if event.type == .flagsChanged {
            guard let tap = HotkeyOption.allCases.first(where: { $0.keyCode == event.keyCode }) else { return }
            if held == tap.modifierFlag {
                pressed = event.keyCode
            } else if held.isEmpty, pressed == event.keyCode {
                choose(tap)
            } else {
                pressed = nil
            }
            return
        }
        if event.keyCode == UInt16(kVK_Escape), held.isEmpty { return stop() }
        guard let shortcut = HotkeyOption.shortcut(keyCode: event.keyCode, modifiers: held, key: HotkeyOption.keyName(event)) else {
            problem = tr("Add ⌘, ⌥ or ⌃, or use an F key, so the key still types.", "请加上 ⌘、⌥ 或 ⌃，或使用 F 键，这样该键仍可正常输入。")
            return
        }
        choose(shortcut)
    }

    private func choose(_ option: HotkeyOption) {
        stop()
        if let other = others.first(where: { $0.value == option }) {
            problem = tr("\(other.key) already uses \(option.displayName).", "“\(other.key)”已在使用 \(option.displayName)。")
            return
        }
        hotkey = option
    }
}
