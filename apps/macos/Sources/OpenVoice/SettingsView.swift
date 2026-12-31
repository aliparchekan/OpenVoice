import ServiceManagement
import SwiftUI

/// The settings. Every change applies at once: the hotkey right away, the
/// rest from the next dictation session.
struct SettingsView: View {
    @ObservedObject private var settings = AppSettings.shared
    @ObservedObject private var supervisor = HostSupervisor.shared
    @ObservedObject private var hostStatus = HostStatus.shared
    @Environment(\.openWindow) private var openWindow
    /// macOS keeps this (System Settings → General → Login Items); read again on appear.
    @State private var opensAtLogin = SMAppService.mainApp.status == .enabled
    @State private var loginProblem: String?
    @State private var helperPermissions: ComputerUseSettings.Permissions?
    @FocusState private var editingEngine: Bool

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
                HotkeyField(mode: .transcribe, hotkey: $settings.transcribeHotkey, others: settings.otherHotkeys(than: .transcribe))
                    .disabled(!settings.useHotkeys)
                HotkeyField(mode: .translate, hotkey: $settings.translateHotkey, others: settings.otherHotkeys(than: .translate))
                    .disabled(!settings.useHotkeys)
                HotkeyField(mode: .respond, hotkey: $settings.respondHotkey, others: settings.otherHotkeys(than: .respond))
                    .disabled(!settings.useHotkeys)
                HotkeyField(mode: .summarize, hotkey: $settings.summaryHotkey, others: settings.otherHotkeys(than: .summarize))
                    .disabled(!settings.useHotkeys)
                Text(tr("Tap a key to start listening hands-free — no need to hold it. It keeps transcribing sentence by sentence as you pause between them, until you tap the same key again (or press Esc) to stop. Transcribe pastes what you said, cleaned up unless you turn that off below. Translate always translates it (see below) before pasting. Agent answers what you said instead, in the Agent window, without pasting. Summary listens through pauses until you tap again, then pastes a summary of everything you said (see below). To change a hotkey, click it, then tap a modifier key on its own (as above) or press a shortcut such as ⌥Space, ⌃⇧D or F5; Esc cancels. A shortcut needs ⌘, ⌥ or ⌃ unless it is an F key, and the system no longer sends it to the app in front. No two can be the same.",
                        "按一下即可开始免提聆听，不需要按住。只要你停顿换气，它就会自动把刚说的那句识别并粘贴，然后继续听下一句，直到再按一次同一个键（或按 Esc）才停止。转写会粘贴你说的话（默认先做口语清理，可在下方关闭）；翻译会先翻译（见下方目标语言）再粘贴；Agent 会回答你说的内容，显示在 Agent 窗口里，不粘贴。摘要会一直听到你再按一次（停顿不会打断），然后粘贴你所说全部内容的摘要（见下方）。要更改热键，点一下它，然后单独轻按一个修饰键（如上），或按下快捷键，例如 ⌥Space、⌃⇧D 或 F5；按 Esc 取消。快捷键需要包含 ⌘、⌥ 或 ⌃（F 键除外），系统不会再把它发给前台应用。热键不能相同。"))
                    .font(.caption)
                    .foregroundStyle(.secondary)
            }

            Section(tr("Dictation", "听写")) {
                Toggle(tr("Hold a hotkey to talk", "按住热键说话"), isOn: $settings.holdToTalk)
                    .disabled(!settings.useHotkeys)
                Text(tr("Held longer than half a second, a hotkey listens until you let go, pauses and all, as one sentence. Any other key or click while it's held cancels it, so a slow ⌘ shortcut doesn't start dictation. A tap still starts and stops hands-free listening.",
                        "按住热键超过半秒，会一直听到你松开为止，中间停顿也算同一句。按住时按下其他键或点按鼠标会取消，所以慢慢按的 ⌘ 快捷键不会开始听写。轻按一下仍是开始和停止免提聆听。"))
                    .font(.caption)
                    .foregroundStyle(.secondary)
                Picker(tr("Insert", "插入"), selection: $settings.insertMode) {
                    Text(tr("As I speak", "边说边插入")).tag(InsertMode.asYouSpeak)
                    Text(tr("After I confirm", "确认后插入")).tag(InsertMode.afterConfirm)
                }
                Text(tr("After I confirm: Transcribe and Translate collect what you say as a draft in the card. When you stop, tap the same hotkey once more to insert it where you started, or press Esc to discard it. If another app or field has focus by then, it is copied instead. Agent never pastes either way.",
                        "确认后插入：转写和翻译会把你说的内容收集成卡片里的草稿。停止后，再按一次同一个热键，把它插入到开始时的位置；按 Esc 则丢弃。如果那时焦点已在别的应用或输入框，则改为复制。Agent 在两种方式下都不粘贴。"))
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
                TranslationSettings()
            }

            Section(tr("Summary", "摘要")) {
                Picker(tr("Summary as", "摘要形式"), selection: $settings.summaryForm) {
                    ForEach(SummaryForm.allCases) { form in
                        Text(form.label).tag(form)
                    }
                }
                Text(tr("Under about 40 words there is nothing to shorten, so what you said is pasted as it is.",
                        "不到约 40 个词（或 80 个汉字）时没有可缩短的内容，会按原样粘贴。"))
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
                Text(tr("How long a pause has to be before the current sentence is considered finished, finalized, and pasted. Shorter feels snappier but risks cutting off slow speakers mid-sentence; longer is more patient but adds latency before pasting. 200–2000 ms (the host's own limit). Agent waits at least 1500 ms, so a pause to think doesn't send half a question.",
                        "说话停顿超过这个时长，就认为这句话说完了，立即识别并粘贴。设得短响应更快，但说话慢的人容易被提前截断；设得长更耐心等待，但粘贴会慢一点。范围 200–2000 毫秒（host 本身的限制）。Agent 至少等 1500 毫秒，免得想一想的停顿把半个问题发出去。"))
                    .font(.caption)
                    .foregroundStyle(.secondary)
            }

            Section(tr("Startup", "启动")) {
                Toggle(tr("Open at login", "登录时打开"), isOn: $opensAtLogin)
                    // Only the app itself can be a login item, not `swift run`.
                    .disabled(Bundle.main.bundleURL.pathExtension != "app")
                    .onChange(of: opensAtLogin) { _, on in setOpensAtLogin(on) }
                if SMAppService.mainApp.status == .requiresApproval {
                    Button(tr("Allow it in Login Items…", "在“登录项”中允许…")) { SMAppService.openSystemSettingsLoginItems() }
                }
                if let loginProblem {
                    Text(loginProblem).font(.caption).foregroundStyle(.red)
                }
                Toggle(tr("Keep models loaded after quitting", "退出后保留已加载的模型"), isOn: $settings.keepModelsLoaded)
                Text(tr("Opened at login, the models load in the background, usually before you need them. Kept loaded, they keep running when you quit OpenVoice, so it is ready at once when you open it again; they hold several GB of memory until you log out, or until you turn this off and quit.",
                        "登录时打开，模型会在后台加载，通常在你需要之前就已就绪。保留加载后，退出 OpenVoice 时模型继续运行，再次打开即可立即使用；它们会一直占用数 GB 内存，直到注销，或关闭此项后再退出。"))
                    .font(.caption)
                    .foregroundStyle(.secondary)
            }
            .onAppear { opensAtLogin = SMAppService.mainApp.status == .enabled }

            Section(tr("Talk", "对话")) {
                talk
            }

            Section(tr("Labs", "实验室")) {
                computerUse
            }

            Section(tr("Host", "Host")) {
                host
            }

            Section(tr("Permissions", "权限")) {
                Button(tr("Check system permissions…", "检查系统权限…")) {
                    openWindow(id: "permissions")
                    NSApp.activate(ignoringOtherApps: true)
                }
                Text(tr("Opens the Microphone / Input Monitoring / Accessibility permissions window.",
                        "打开麦克风 / 输入监控 / 辅助功能权限窗口。"))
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
    /// A hotkey's picker, without the keys the other modes have.
    /// The other modes' hotkeys, by mode name: one key can't start two modes.
    private func otherHotkeys(than mode: DictationMode) -> [String: HotkeyOption] {
        let all: [DictationMode: HotkeyOption] = [.transcribe: settings.transcribeHotkey, .translate: settings.translateHotkey,
                                                  .respond: settings.respondHotkey, .summarize: settings.summaryHotkey]
        return Dictionary(uniqueKeysWithValues: all.filter { $0.key != mode }.map { ($0.key.label, $0.value) })
    }

    /// The talk window (Speak): off by default.
    @ViewBuilder private var talk: some View {
        Toggle(tr("Talk with Agent aloud", "与 Agent 语音对话"), isOn: $settings.agentTalk)
        Text(tr("Adds a Talk tab and a Talk Window row in the menu bar. Agent answers with a voice, and you can talk over it. Needs the Rust host and one more model (2.5 GB, in the Model tab).",
                "添加「对话」标签页和菜单栏中的「对话窗口」。Agent 会用语音回答，你可以随时打断。需要 Rust host 和一个额外的模型（2.5 GB，见「模型」标签页）。"))
            .font(.caption)
            .foregroundStyle(.secondary)
    }

    /// Computer use: Agent operating Mac apps. Its permissions belong to the computer-use helper app; Set up… asks for them and tells what it found, the other buttons open the panes.
    @ViewBuilder private var computerUse: some View {
        Toggle(tr("Let the agent use apps on this Mac", "允许 agent 使用这台 Mac 上的应用"), isOn: $settings.computerUse.enabled)
        if settings.computerUse.enabled {
            if !hostStatus.offersComputerUse {
                Text(tr("The host running now does not offer this, so Agent only answers.",
                        "当前运行的 host 不提供此功能，Agent 只会回答。"))
                    .font(.caption)
                    .foregroundStyle(.orange)
            } else if let wait = supervisor.computerUseWait {
                Text(tr("Agent only answers for now. ", "Agent 目前只会回答。") + DictationController.describe(wait))
                    .font(.caption)
                    .foregroundStyle(.orange)
            }
            Picker(tr("Input", "输入方式"), selection: $settings.computerUse.input) {
                Text(tr("Background — you keep working", "后台——你可以继续工作")).tag(CUAInput.background)
                Text(tr("Foreground — hands off, faster", "前台——请勿触碰，更快")).tag(CUAInput.foreground)
            }
            ForEach(settings.computerUse.alwaysApps, id: \.self) { app in
                LabeledContent(app) {
                    Button(tr("Remove", "移除")) { AgentChat.shared.revoke(app) }
                }
            }
            if !settings.computerUse.alwaysApps.isEmpty {
                Text(tr("Agent doesn't ask about these apps. Removing one ends a running Agent session and restarts the host, so that Agent asks again.",
                        "Agent 使用这些应用时不再询问。移除后会结束正在进行的 Agent 会话并重启 host，之后 Agent 会重新询问。"))
                    .font(.caption)
                    .foregroundStyle(.secondary)
            }
            TextField(tr("Engine Python", "引擎 Python"), text: $settings.computerUse.enginePython,
                      prompt: HostSupervisor.bundledEngine == nil ? Text("/path/to/computer-use/.venv/bin/python")
                          : Text(tr("The engine in this app", "本 app 内置的引擎")))
                .focused($editingEngine)
                .onSubmit { supervisor.applyNotesAndTools() }
                .onChange(of: editingEngine) { _, now in if !now { supervisor.applyNotesAndTools() } }
            LabeledContent(tr("The computer-use helper app needs", "电脑操作辅助应用需要")) {
                HStack {
                    if let python = settings.computerUse.engine(bundled: HostSupervisor.bundledEngine) {
                        Button(tr("Set up…", "设置…")) {
                            helperPermissions = nil
                            Task { helperPermissions = await ComputerUseSettings.askForPermissions(python: python) }
                        }
                    }
                    Button(tr("Accessibility", "辅助功能")) { Self.openPrivacy("Privacy_Accessibility") }
                    Button(tr("Screen Recording", "屏幕录制")) { Self.openPrivacy("Privacy_ScreenCapture") }
                }
            }
            switch helperPermissions {
            case .given:
                Text(tr("Jiuwen CUA has both permissions.", "Jiuwen CUA 已获得两项权限。"))
                    .font(.caption)
                    .foregroundStyle(.secondary)
            case .missing(let helper):
                Text(ComputerUseSettings.permissionSteps())
                    .font(.caption)
                    .foregroundStyle(.secondary)
                if let helper {
                    Button(tr("Copy Jiuwen CUA's Path", "复制 Jiuwen CUA 的路径")) {
                        NSPasteboard.general.clearContents()
                        NSPasteboard.general.setString(helper, forType: .string)
                    }
                }
            case .failed:
                Text(tr("The computer-use engine didn't start. If Engine Python names one of your own, check it.",
                        "电脑操作引擎未能启动。如果「引擎 Python」填写的是你自己的引擎，请检查它。"))
                    .font(.caption)
                    .foregroundStyle(.orange)
            case nil:
                EmptyView()
            }
            Text(tr("The model it uses is chosen in the Model tab.", "它使用的模型在「模型」标签页中选择。"))
                .font(.caption)
                .foregroundStyle(.secondary)
        }
        Text(HostSupervisor.bundledEngine == nil
             ? tr("Experimental. This build has no engine inside: build one and give its Python above.",
                  "实验功能。这个构建没有内置引擎：请自行构建，并在上方填写它的 Python。")
             : tr("Experimental. Leave Engine Python empty to use the engine in this app.",
                  "实验功能。引擎 Python 留空即使用本 app 内置的引擎。"))
            .font(.caption)
            .foregroundStyle(.secondary)
    }

    private func setOpensAtLogin(_ on: Bool) {
        guard on != (SMAppService.mainApp.status == .enabled) else { return }
        do {
            if on { try SMAppService.mainApp.register() } else { try SMAppService.mainApp.unregister() }
            loginProblem = nil
        } catch {
            loginProblem = error.localizedDescription
            opensAtLogin = SMAppService.mainApp.status == .enabled
        }
    }

    /// The Rust host works as the Python one, Notes too (#318).
    /// `canSwitch`: the Python host is bundled too.
    private func rustHostCaption(canSwitch: Bool) -> some View {
        let same = tr("In this app the Rust host works the same, with the same models.",
                      "在这个 app 里，Rust host 用起来一样，模型也相同。")
        let advice = canSwitch
            ? tr(" It is new: if something doesn't work, switch back to Python.", "它还是新的：如有问题，请切回 Python。")
            : tr(" This build has only the Rust host.", "这个构建只有 Rust host。")
        return Text(same + advice)
            .font(.caption)
            .foregroundStyle(.secondary)
    }

    private static func openPrivacy(_ pane: String) {
        if let url = URL(string: "x-apple.systempreferences:com.apple.preference.security?\(pane)") { NSWorkspace.shared.open(url) }
    }

    @ViewBuilder private var host: some View {
        if !HostSupervisor.hasBundledHost && supervisor.state == .off {
            Text(tr("This build has no host inside: start one at \(AppSettings.hostURL.absoluteString)",
                    "这个构建没有内置 host：请在 \(AppSettings.hostURL.absoluteString) 启动一个"))
                .foregroundStyle(.orange)
        }
        if HostSupervisor.canChooseHost {
            Picker(tr("Run the host with", "Host 运行方式"), selection: $settings.hostImplementation) {
                Text(tr("Rust (default)", "Rust（默认）")).tag(HostImplementation.rust)
                Text("Python").tag(HostImplementation.python)
            }
            if supervisor.rustHostFellBack {
                HStack {
                    Text(tr("The Rust host kept stopping, so the Python host runs instead.",
                            "Rust host 反复退出，已改用 Python host。"))
                        .font(.caption)
                        .foregroundStyle(.orange)
                    Button(tr("Try Rust again", "再试 Rust")) { supervisor.applyHostImplementation() }
                        .controlSize(.small)
                }
            } else if settings.hostImplementation == .rust {
                rustHostCaption(canSwitch: true)
            }
        } else if HostSupervisor.bundledRustHost != nil {
            rustHostCaption(canSwitch: false)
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
    let mode: DictationMode
    @Binding var hotkey: HotkeyOption
    /// The other modes' hotkeys, by mode name: one key can't start two modes.
    let others: [String: HotkeyOption]
    @ObservedObject private var recorder = HotkeyRecorder.shared

    var body: some View {
        LabeledContent(mode.label) {
            VStack(alignment: .trailing, spacing: 2) {
                Button(recorder.recording == mode ? tr("Tap a modifier or press a shortcut…", "轻按修饰键或按下快捷键…") : hotkey.displayName) {
                    if recorder.recording == mode {
                        recorder.end()
                    } else {
                        recorder.start(mode, current: hotkey, others: others) { hotkey = $0 }
                    }
                }
                .monospacedDigit()
                if let problem = recorder.problem, problem.mode == mode {
                    Text(problem.text).font(.caption).foregroundStyle(.red)
                } else if recorder.unavailable.contains(hotkey) {
                    Text(tr("Couldn't use \(hotkey.displayName): another of OpenVoice's hotkeys has it. Choose another.",
                            "无法使用 \(hotkey.displayName)：OpenVoice 的另一个热键已在使用。请换一个。"))
                        .font(.caption).foregroundStyle(.red)
                }
            }
        }
        .onDisappear { if recorder.recording == mode { recorder.end() } }
    }
}
