import SwiftUI

/// Opens by itself until it's finished with Done or Don't Show Again, and from
/// the menu's Getting Started… at any time (see OpenVoiceApp's MenuBarIcon).
/// Settings → Permissions and the menu's missing-permission warning instead
/// open PermissionsCheckView, a separate, non-walkthrough window — see there.
/// Seven stages: Welcome, Permissions, AI Setup, Shortcuts, a live Demo, a
/// few settings to Personalize, and Ready to use. Permissions are checked
/// every second while open, so granting one in System Settings and coming
/// back updates the dots; Input Monitoring only after OpenVoice reopens,
/// which it offers.
///
/// Keeps attention on the walkthrough without an elevated window level or
/// dimming overlays — both fought System Settings and other Spaces (see the
/// history of #253). OnboardingRules.blocks says which of this app's own
/// windows are off limits at a stage: the menu and the hotkeys don't open
/// them, and if one becomes key anyway, this window retakes focus. Agent and
/// Translate float above normal windows, so they are hidden too. System
/// Settings, opened from the Permissions step, is a different app: its
/// windows becoming key never reaches this process, so it isn't fought for
/// the front. Don't Show Again (on any stage) ends onboarding
/// immediately, same as Done on the last one.
///
/// Chrome (the dividers, step dots, Back/Don't Show Again/primary) is shared in one
/// place here; each stage below is content only.
enum OnboardingStage: Int, CaseIterable {
    case welcome, permissions, aiSetup, shortcuts, demo, personalize, ready
}

/// What the onboarding window does, apart from the view so it can be tested.
enum OnboardingRules {
    /// Resume at Permissions instead of restarting from Welcome if the user
    /// already started granting permissions but hasn't finished onboarding
    /// yet, most commonly right after reopen() relaunches the app to pick up
    /// a newly granted Input Monitoring.
    static func firstStage(inputMonitoringRequested: Bool, completed: Bool) -> OnboardingStage {
        inputMonitoringRequested && !completed ? .permissions : .welcome
    }

    /// How the walkthrough ends. Only Done and Don't Show Again finish it;
    /// closing the window or quitting leaves it to open again.
    enum Ending { case done, dontShowAgain, closed, quit }

    static func finishes(_ ending: Ending) -> Bool {
        ending == .done || ending == .dontShowAgain
    }

    /// What asks for the walkthrough: launch, opening the app again while it
    /// runs, or the menu's Getting Started….
    enum Request { case launch, reopen, menu }

    enum Opening: Equatable { case no, afterRecording, now }

    /// By itself only until it's finished; from the menu at any time. Never
    /// over a recording or an answer: its first stages hide the Agent and
    /// Translate windows, and with them the stop and Allow buttons.
    static func opening(_ request: Request, completed: Bool, recording: Bool) -> Opening {
        guard request == .menu || !completed else { return .no }
        return recording ? .afterRecording : .now
    }

    /// OpenVoice's other windows.
    enum OtherWindow: CaseIterable { case settings, permissionsCheck, agent, translate }

    /// Whether the walkthrough, at `stage` (nil: not open), keeps `window`
    /// from being used. Agent and Translate are free from the Demo stage on,
    /// which invites trying their hotkeys.
    static func blocks(_ window: OtherWindow, during stage: OnboardingStage?) -> Bool {
        guard let stage else { return false }
        switch window {
        case .settings, .permissionsCheck: return true
        case .agent, .translate: return stage.rawValue < OnboardingStage.demo.rawValue
        }
    }
}

struct OnboardingView: View {
    @ObservedObject private var permissions = Permissions.shared
    @ObservedObject private var settings = AppSettings.shared
    @Environment(\.dismissWindow) private var dismissWindow
    @State private var stage: OnboardingStage
    // Window(_:id:)'s title argument only sets the NSWindow's title once, at
    // creation: switching language while this window is already open needs
    // this applied again by hand.
    @State private var hostWindow: NSWindow?

    init() {
        _stage = State(initialValue: OnboardingRules.firstStage(
            inputMonitoringRequested: Permissions.shared.inputMonitoringRequested,
            completed: AppSettings.shared.hasCompletedOnboarding))
    }

    var body: some View {
        VStack(spacing: 0) {
            Divider()
            ScrollView {
                stageContent
                    .padding(32)
                    .frame(maxWidth: .infinity, alignment: .leading)
            }
            Divider()
            StepFooter(
                back: backAction,
                skip: { finish(.dontShowAgain) },
                primaryTitle: primaryTitle,
                primary: primary,
                current: stage.rawValue,
                total: OnboardingStage.allCases.count
            )
            .padding(.horizontal, 24)
            .padding(.vertical, 16)
        }
        // Most stage/row views below call tr() without observing AppSettings
        // themselves (only the ones that also bind a setting do), so without
        // this id() switching language wouldn't redraw their text until some
        // other state change happened to force it.
        .id(settings.appLanguage)
        .frame(width: 680, height: 520)
        // Closing the window doesn't finish onboarding (OnboardingRules.finishes):
        // it opens again at the next launch, or when the app is opened again.
        .onDisappear { ended(.closed) }
        .background(WindowAccessor { hostWindow = $0 })
        .onChange(of: settings.appLanguage) {
            hostWindow?.title = tr("OpenVoice — Getting Started", "OpenVoice — 新手指南")
        }
        .onAppear {
            KnownWindows.shared.walkthrough = stage
            hideBlockedWindows()
        }
        .onChange(of: stage) {
            // Not after finish(): the walkthrough is over.
            guard KnownWindows.shared.walkthrough != nil else { return }
            KnownWindows.shared.walkthrough = stage
            hideBlockedWindows()
        }
        // Before macOS makes another window key in its place, which would
        // otherwise bring the walkthrough straight back.
        .onReceive(NotificationCenter.default.publisher(for: NSWindow.willCloseNotification)) { note in
            if let window = note.object as? NSWindow, window === hostWindow { KnownWindows.shared.walkthrough = nil }
        }
        // System Settings (a different process) never posts this
        // notification to us, so it's never fought for the front.
        .onReceive(NotificationCenter.default.publisher(for: NSWindow.didBecomeKeyNotification)) { note in
            guard let window = note.object as? NSWindow, let hostWindow, hostWindow.isVisible,
                  let other = KnownWindows.shared.kind(of: window),
                  OnboardingRules.blocks(other, during: KnownWindows.shared.walkthrough) else { return }
            hideBlockedWindows()
            hostWindow.makeKeyAndOrderFront(nil)
        }
        .task {
            while !Task.isCancelled {
                permissions.refresh()
                try? await Task.sleep(for: .seconds(1))
            }
        }
    }

    /// Agent and Translate float, so ordering this window front wouldn't
    /// uncover it. Hidden, they keep what they show, as when closed.
    private func hideBlockedWindows() {
        let stage = KnownWindows.shared.walkthrough
        if OnboardingRules.blocks(.agent, during: stage) {
            AgentChat.shared.visibleWindow?.orderOut(nil)
            TalkChat.shared.close()
        }
        if OnboardingRules.blocks(.translate, during: stage) { TranslateLog.shared.visibleWindow?.orderOut(nil) }
    }

    @ViewBuilder private var stageContent: some View {
        switch stage {
        case .welcome: WelcomeStep()
        case .permissions: PermissionsStep()
        case .aiSetup: AISetupStep()
        case .shortcuts: ShortcutsStep()
        case .demo: DemoStep()
        case .personalize: PersonalizeStep()
        case .ready: ReadyStep()
        }
    }

    private var primaryTitle: String {
        switch stage {
        case .welcome: tr("Get Started", "开始")
        case .permissions: permissions.allGranted ? tr("Continue", "继续") : tr("Continue without granting", "暂不授权，继续")
        case .ready: tr("Done", "完成")
        default: tr("Continue", "继续")
        }
    }

    /// nil on the first stage, so StepFooter hides the Back button there.
    private var backAction: (() -> Void)? {
        if stage == .welcome { return nil }
        return { self.back() }
    }

    private func back() {
        if let previous = OnboardingStage(rawValue: stage.rawValue - 1) { stage = previous }
    }

    private func primary() {
        if let next = OnboardingStage(rawValue: stage.rawValue + 1) { stage = next } else { finish(.done) }
    }

    private func finish(_ ending: OnboardingRules.Ending) {
        ended(ending)
        dismissWindow(id: "onboarding")
    }

    private func ended(_ ending: OnboardingRules.Ending) {
        if OnboardingRules.finishes(ending) { settings.hasCompletedOnboarding = true }
        KnownWindows.shared.walkthrough = nil
    }
}

/// The standalone permissions check, opened by Settings' "Check system
/// permissions…" and the menu's missing-permission warning — reuses
/// PermissionsStep's content, but as its own plain window with a Done
/// button, not a stage inside the full OnboardingView walkthrough (that
/// window's dots/Back/Skip chrome made a quick re-check look like the
/// whole first-run tutorial again).
struct PermissionsCheckView: View {
    @ObservedObject private var permissions = Permissions.shared
    @ObservedObject private var settings = AppSettings.shared
    @Environment(\.dismissWindow) private var dismissWindow
    @State private var hostWindow: NSWindow?

    var body: some View {
        VStack(alignment: .leading, spacing: 16) {
            PermissionsStep()
            HStack {
                Spacer()
                Button(tr("Done", "完成")) { dismissWindow(id: "permissions") }
                    .keyboardShortcut(.defaultAction)
            }
        }
        // PermissionsStep calls tr() without observing AppSettings itself,
        // so without this switching language wouldn't redraw its text.
        .id(settings.appLanguage)
        .padding(24)
        .frame(width: 460)
        .background(WindowAccessor { hostWindow = $0; KnownWindows.shared.permissionsCheck = $0 })
        .onChange(of: settings.appLanguage) {
            hostWindow?.title = tr("OpenVoice — Permissions", "OpenVoice — 权限")
        }
        .task {
            while !Task.isCancelled {
                permissions.refresh()
                try? await Task.sleep(for: .seconds(1))
            }
        }
    }
}

/// The footer every stage shares: Back and Don't Show Again on the left, a primary pill on
/// the right. The step dots are a layer of their own, centered in the window,
/// so they stay put when the primary title's width changes.
private struct StepFooter: View {
    let back: (() -> Void)?
    let skip: () -> Void
    let primaryTitle: String
    let primary: () -> Void
    let current: Int
    let total: Int

    var body: some View {
        HStack {
            // On the left, clear of the centered step dots, which would cover its long title.
            HStack(spacing: 16) {
                Button(tr("Back", "返回"), action: back ?? {})
                    .buttonStyle(.plain)
                    .foregroundStyle(.secondary)
                    .opacity(back == nil ? 0 : 1)
                    .disabled(back == nil)
                Button(tr("Don't Show Again", "不再显示"), action: skip)
                    .buttonStyle(.plain)
                    .foregroundStyle(.secondary)
            }
            Spacer()
            Button(primaryTitle, action: primary)
                .buttonStyle(PillButtonStyle())
                .keyboardShortcut(.defaultAction)
        }
        .overlay { StepDots(current: current, total: total) }
    }
}

/// A filled capsule — the primary action, as in the reference mockup. Fixed
/// black (as the mockup draws it) nearly disappears in a dark window, so this
/// uses the accent color instead, which adapts to both appearances.
private struct PillButtonStyle: ButtonStyle {
    func makeBody(configuration: Configuration) -> some View {
        configuration.label
            .font(.body.weight(.semibold))
            .foregroundStyle(.white)
            .padding(.horizontal, 22)
            .padding(.vertical, 9)
            .background(Capsule().fill(Color.accentColor.opacity(configuration.isPressed ? 0.7 : 1)))
    }
}

/// An outlined capsule — a secondary action inline with content, e.g. "Enable".
private struct OutlinePillButtonStyle: ButtonStyle {
    func makeBody(configuration: Configuration) -> some View {
        configuration.label
            .font(.callout.weight(.medium))
            .padding(.horizontal, 16)
            .padding(.vertical, 6)
            .background(Capsule().strokeBorder(Color.secondary.opacity(0.4)))
            .opacity(configuration.isPressed ? 0.6 : 1)
    }
}

/// 1. The brand mark, a one-line value prop, and three short feature pills.
private struct WelcomeStep: View {
    var body: some View {
        VStack(spacing: 20) {
            HStack {
                Spacer()
                LanguageToggle()
            }

            BrandIconView(size: 84)

            VStack(spacing: 8) {
                Text(tr("Your voice. Your words.", "开口即写，表达自如。"))
                    .font(.largeTitle.bold())
                Text(tr("Turn natural speech into clear, polished text — wherever you type on this Mac.",
                        "随时随地，把自然的话语变成清晰得体的文字——就在你打字的地方。"))
                    .font(.callout)
                    .foregroundStyle(.secondary)
                    .multilineTextAlignment(.center)
            }

            HStack(spacing: 28) {
                FeaturePill(icon: "lock.shield", label: tr("Local-first", "本地优先"))
                FeaturePill(icon: "bolt.fill", label: tr("Fast", "快速"))
                FeaturePill(icon: "mic.fill", label: tr("Effortless", "省心"))
            }
        }
        .frame(maxWidth: .infinity)
    }
}

/// Lets the user pick the onboarding's (and app's) language before reading
/// any of it — same `AppSettings.appLanguage` the Settings picker uses.
///
/// The selected language is white on the accent color, as in
/// PillButtonStyle, so it reads in both light and dark mode.
private struct LanguageToggle: View {
    @ObservedObject private var settings = AppSettings.shared

    var body: some View {
        HStack(spacing: 2) {
            ForEach(AppLanguage.allCases) { language in
                Button(language.displayName) { settings.appLanguage = language }
                    .buttonStyle(.plain)
                    .font(.caption.weight(.medium))
                    .padding(.horizontal, 10)
                    .padding(.vertical, 4)
                    .foregroundStyle(settings.appLanguage == language ? Color.white : .secondary)
                    .background(settings.appLanguage == language ? Capsule().fill(Color.accentColor) : nil)
            }
        }
        .padding(2)
        .background(Capsule().fill(Color.secondary.opacity(0.12)))
    }
}

private struct FeaturePill: View {
    let icon: String
    let label: String

    var body: some View {
        HStack(spacing: 6) {
            Image(systemName: icon)
            Text(label)
        }
        .font(.callout)
        .foregroundStyle(.secondary)
    }
}

/// 2. Microphone, Input Monitoring and Accessibility.
private struct PermissionsStep: View {
    @ObservedObject private var permissions = Permissions.shared

    var body: some View {
        VStack(alignment: .leading, spacing: 16) {
            Text(tr("Let's enable a few permissions", "开启几项权限"))
                .font(.title.bold())
            Text(PermissionGuide.choosesApps()
                 ? tr("OpenVoice needs these to work across your Mac. If it isn't in a list in System Settings, click + under the list and choose OpenVoice in Applications.",
                      "OpenVoice 需要这些权限才能在你的 Mac 上工作。如果系统设置的列表里没有它，点击列表下方的 +，在“应用程序”中选择 OpenVoice。")
                 : tr("OpenVoice needs these to work across your Mac. If it isn't in a list in System Settings, drag its icon into the list.",
                      "OpenVoice 需要这些权限才能在你的 Mac 上工作。如果系统设置的列表里没有它，把它的图标拖进列表即可。"))
                .font(.callout)
                .foregroundStyle(.secondary)

            PermissionRow(
                icon: "mic.fill",
                title: tr("Microphone", "麦克风"),
                detail: tr("Capture your voice", "记录你说的话"),
                granted: permissions.microphone,
                action: permissions.requestMicrophone
            )
            // Accessibility applies right away; Input Monitoring only after
            // a reopen. Granting it last makes "Reopen OpenVoice" the one
            // thing left to do, right below it, instead of a step in the
            // middle of the list.
            PermissionRow(
                icon: "accessibility",
                title: tr("Accessibility", "辅助功能"),
                detail: tr("Insert text into your active app", "把结果插入到你正在使用的应用"),
                granted: permissions.accessibility,
                action: permissions.requestAccessibility,
                draggable: true
            )
            PermissionRow(
                icon: "keyboard",
                title: tr("Input Monitoring", "输入监控"),
                detail: tr("Detect your recording shortcut", "检测你的录音快捷键"),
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
                .padding(.leading, 54)
            }
        }
    }
}

/// 3. Download the two models — the first half of the old GetStartedView.
private struct AISetupStep: View {
    @ObservedObject private var settings = AppSettings.shared

    var body: some View {
        VStack(alignment: .leading, spacing: 16) {
            Text(tr("AI Setup", "模型设置"))
                .font(.title.bold())
            Text(tr("Everything runs on this Mac — Local First, by design: no voice data leaves it unless you opt in to a cloud provider for a stage.",
                    "一切都在本机运行——本地优先是本项目的设计原则：除非你为某个环节主动选择云端服务，否则语音数据不会离开本机。"))
                .font(.callout)
                .foregroundStyle(.secondary)

            if HostSupervisor.bundledRuntime != nil {
                ModelDownloadRow(service: .asr, name: tr("Speech model", "语音模型"),
                                 detail: "\(settings.speechModel.name) · \(settings.speechModel.download)")
                ModelDownloadRow(service: .llm, name: tr("Text model", "文本模型"),
                                 detail: tr("Qwen3 4B · 2.3 GB · cleans up, translates and answers", "Qwen3 4B · 2.3 GB · 清理、翻译和回答"))
                Text(tr("Each loads as soon as it is downloaded, and at every launch (up to a minute). Other speech models: Model tab.",
                        "每个模型下载完就会加载，之后每次启动也会加载（最多一分钟）。其他语音模型见“模型”标签页。"))
                    .font(.caption)
                    .foregroundStyle(.secondary)
            } else {
                Text(tr("This build has no model runtime, so it can't download models: start the host and its models yourself (apps/macos/README.md).",
                        "此版本没有模型运行环境，无法下载模型：请自行启动 host 和模型（见 apps/macos/README.md）。"))
                    .font(.caption)
                    .foregroundStyle(.secondary)
            }
        }
    }
}

/// 4. The four hotkeys, each editable in place (the real HotkeyRecorder, as Settings' HotkeyField also uses).
private struct ShortcutsStep: View {
    @ObservedObject private var settings = AppSettings.shared
    private let columns = [GridItem(.flexible(), spacing: 16), GridItem(.flexible(), spacing: 16)]

    var body: some View {
        VStack(alignment: .leading, spacing: 16) {
            Text(tr("Shortcuts", "快捷键"))
                .font(.title.bold())
            Text(tr("OpenVoice's four modes, each its own key. Click a key below to change it: tap a modifier on its own, or press a shortcut such as ⌥Space. Esc cancels.",
                    "OpenVoice 的四种工作模式，各有自己的热键。点下方的键即可更改：单独轻按一个修饰键，或按下快捷键，例如 ⌥Space。按 Esc 取消。"))
                .font(.callout)
                .foregroundStyle(.secondary)

            if settings.useHotkeys {
                LazyVGrid(columns: columns, spacing: 16) {
                    ModeCard(mode: .transcribe, hotkey: $settings.transcribeHotkey, others: settings.otherHotkeys(than: .transcribe), tint: .blue,
                             detail: tr("Say it, and it's written.", "你说什么，就写什么。"))
                    ModeCard(mode: .translate, hotkey: $settings.translateHotkey, others: settings.otherHotkeys(than: .translate), tint: .purple,
                             detail: tr("Speak your language, get theirs.", "说熟悉的语言，写目标语言。"))
                    ModeCard(mode: .respond, hotkey: $settings.respondHotkey, others: settings.otherHotkeys(than: .respond), tint: .green,
                             detail: tr("Ask out loud, get an answer.", "开口提问，获取 AI 回答。"))
                    ModeCard(mode: .summarize, hotkey: $settings.summaryHotkey, others: settings.otherHotkeys(than: .summarize), tint: .orange,
                             detail: tr("Just talk — the key points write themselves.", "随意说，自动提炼重点。"))
                }

                Divider()
                Toggle(tr("Hold a hotkey to talk", "按住热键说话"), isOn: $settings.holdToTalk)
                Text(tr("Off: tap to start and stop. On: hold to talk, like a walkie-talkie.",
                        "关闭：轻按开始和停止。开启：按住说话，像对讲机一样。"))
                    .font(.caption)
                    .foregroundStyle(.secondary)
            } else {
                Text(tr("Hotkeys are off: start a mode from the menu bar dropdown, and stop it with Stop on the card (or Esc). Turn them back on in Settings → Hotkeys.",
                        "热键已关闭：从菜单栏下拉菜单开始各模式，用卡片上的“停止”（或 Esc）停止。可在 设置 → 热键 中重新打开。"))
                    .font(.callout)
                    .foregroundStyle(.secondary)
            }
        }
    }
}

/// One of the four modes: its icon, an editable hotkey badge (the real
/// HotkeyRecorder, same as Settings), name and a one-line example.
private struct ModeCard: View {
    let mode: DictationMode
    @Binding var hotkey: HotkeyOption
    let others: [String: HotkeyOption]
    let tint: Color
    let detail: String
    @ObservedObject private var recorder = HotkeyRecorder.shared

    var body: some View {
        VStack(alignment: .leading, spacing: 10) {
            HStack {
                Image(systemName: mode.iconName)
                    .font(.title3)
                    .foregroundStyle(tint)
                Spacer()
                Button(recorder.recording == mode ? tr("Press a key…", "按下按键…") : hotkey.displayName) {
                    if recorder.recording == mode {
                        recorder.end()
                    } else {
                        recorder.start(mode, current: hotkey, others: others) { hotkey = $0 }
                    }
                }
                .buttonStyle(.plain)
                .font(.caption.weight(.medium))
                .padding(.horizontal, 8)
                .padding(.vertical, 3)
                .background(Capsule().fill(Color.secondary.opacity(0.12)))
            }
            Text(mode.label).bold()
            if let problem = recorder.problem, problem.mode == mode {
                Text(problem.text).font(.caption).foregroundStyle(.red)
            } else if recorder.unavailable.contains(hotkey) {
                Text(tr("Another hotkey already uses this key.", "另一个热键已在使用此按键。"))
                    .font(.caption).foregroundStyle(.red)
            } else {
                Text(detail)
                    .font(.caption)
                    .foregroundStyle(.secondary)
            }
        }
        .padding(16)
        .frame(maxWidth: .infinity, alignment: .leading)
        .background(RoundedRectangle(cornerRadius: 12, style: .continuous).strokeBorder(Color.secondary.opacity(0.2)))
        .onDisappear { if recorder.recording == mode { recorder.end() } }
    }
}

/// 5. The real try-it box: a global hotkey pastes into whatever has focus, same as production.
private struct DemoStep: View {
    @ObservedObject private var settings = AppSettings.shared
    @ObservedObject private var permissions = Permissions.shared
    @State private var tryIt = ""

    var body: some View {
        VStack(alignment: .leading, spacing: 16) {
            Text(tr("Try it", "试一试"))
                .font(.title.bold())

            if permissions.microphone && permissions.accessibility {
                if settings.useHotkeys {
                    Text(tr("Click in the box, tap \(settings.transcribeHotkey.displayName), say the sentence below, then tap it again:",
                            "点一下下面的框，按一下 \(settings.transcribeHotkey.displayName)，说下面这句话，再按一下："))
                        .font(.callout)
                        .foregroundStyle(.secondary)
                } else {
                    Text(tr("Click in the box, choose Transcribe in the menu bar, and say the sentence below:",
                            "点一下下面的框，在菜单栏中选择“转写”，然后说下面这句话："))
                        .font(.callout)
                        .foregroundStyle(.secondary)
                }
                Text(tr("“Remind me to send the report by Friday.”", "“提醒我周五之前发送报告。”"))
                    .italic()
                    .foregroundStyle(.secondary)

                TextEditor(text: $tryIt)
                    .font(.body)
                    .frame(height: 60)
                    .overlay(RoundedRectangle(cornerRadius: 4).stroke(.separator))
                Text(tr("Translate and Summary paste the same way; Agent answers in its own window instead of pasting — try its hotkey too if you like.",
                        "翻译和摘要也是这样粘贴；Agent 会在自己的窗口里回答，不会粘贴——也可以试试它的热键。"))
                    .font(.caption)
                    .foregroundStyle(.secondary)
            } else {
                Text(tr("This needs the Microphone and Accessibility permissions: go Back to the Permissions stage to allow them.",
                        "这需要“麦克风”和“辅助功能”权限：返回“权限”步骤去允许。"))
                    .font(.caption)
                    .foregroundStyle(.orange)
            }
        }
    }
}

/// 6. A few settings worth knowing about, taught as what it does → an example → set it —
/// using AppSettings.shared directly, the same bindings Settings itself uses.
private struct PersonalizeStep: View {
    @ObservedObject private var settings = AppSettings.shared

    var body: some View {
        VStack(alignment: .leading, spacing: 16) {
            Text(tr("Personalize", "个性化设置"))
                .font(.title.bold())
            Text(tr("A few settings worth knowing about — all changeable later in Settings.",
                    "有几个设置值得了解一下——之后也可以随时在“设置”里修改。"))
                .font(.callout)
                .foregroundStyle(.secondary)

            VStack(alignment: .leading, spacing: 6) {
                Toggle(tr("Clean up speech", "口语清理"), isOn: $settings.cleanUp)
                Text(tr("Removes filler words, stutters, and false starts before pasting. For example, “Um, I think we should, uh, finish this by Friday” becomes “I think we should finish this by Friday.”",
                        "粘贴前自动去掉语气词、结巴和说错重来的部分。例如，「嗯，我觉得我们应该，呃，周五之前完成这个」会变成「我觉得我们应该周五之前完成这个」。"))
                    .font(.caption)
                    .foregroundStyle(.secondary)
            }

            Divider()

            VStack(alignment: .leading, spacing: 6) {
                Picker(tr("Translate to", "翻译目标语言"), selection: $settings.targetLanguage) {
                    ForEach(LanguagePreset.all, id: \.code) { preset in
                        Text(preset.label).tag(preset.code)
                    }
                }
                Text(tr("When you use Translate, it pastes what you said translated into this target language — not the language you spoke.",
                        "使用「翻译」模式时，粘贴的是翻译成这个目标语言的内容，而不是你说话的原文。"))
                    .font(.caption)
                    .foregroundStyle(.secondary)
            }

            Divider()

            VStack(alignment: .leading, spacing: 6) {
                Picker(tr("Summary as", "摘要形式"), selection: $settings.summaryForm) {
                    ForEach(SummaryForm.allCases) { form in
                        Text(form.label).tag(form)
                    }
                }
                Text(tr("What the Summary hotkey pastes: one paragraph, or a bulleted list.",
                        "「摘要」热键会粘贴成一段话，还是一份要点列表。"))
                    .font(.caption)
                    .foregroundStyle(.secondary)
            }

            Divider()

            VStack(alignment: .leading, spacing: 6) {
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
                Text(tr("Sets how long a pause while speaking is allowed. Once a pause reaches this length, the current sentence is transcribed and pasted automatically, while listening continues for the next one. Shorter means a faster response, but may cut off a sentence you haven't finished; longer gives you more time to think, but text appears with a slight delay. Agent mode always waits at least 1,500 ms, so a brief pause doesn't submit an incomplete instruction.",
                        "设置说话时允许的停顿时长。停顿达到该时长后，系统会自动转录并粘贴当前语句，同时继续聆听下一句。时长越短，响应越快，但可能将尚未说完的语句提前截断；时长越长，留给思考的时间越多，但文字上屏会略有延迟。Agent 模式始终至少等待 1,500 毫秒，避免因短暂停顿而提交不完整的指令。"))
                    .font(.caption)
                    .foregroundStyle(.secondary)
            }
        }
    }
}

/// 7. Where the app lives, the main hotkey recap, and how to replay this later.
private struct ReadyStep: View {
    @ObservedObject private var settings = AppSettings.shared

    var body: some View {
        VStack(alignment: .leading, spacing: 16) {
            Text(tr("You're all set", "一切就绪"))
                .font(.title.bold())
            Text(tr("OpenVoice lives in the menu bar — click its icon anytime for status, the Translate and Agent windows, and Settings.",
                    "OpenVoice 常驻在菜单栏——随时点一下它的图标，就能看到状态、打开翻译和 Agent 窗口，以及设置。"))
                .font(.callout)
                .foregroundStyle(.secondary)
            if settings.useHotkeys {
                Text(tr("Tap \(settings.transcribeHotkey.displayName) anywhere to start Transcribe.",
                        "在任何地方按一下 \(settings.transcribeHotkey.displayName) 即可开始“转写”。"))
                    .font(.callout)
            }
            Text(tr("If a permission ever needs checking again, Settings → Permissions → “Check system permissions…” has it.",
                    "如果以后需要再检查权限，去 设置 → 权限 → “检查系统权限…” 就能找到。"))
                .font(.caption)
                .foregroundStyle(.secondary)
        }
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
                switch supervisor.states[supervisor.server(of: service)] {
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
    }
}

/// An icon in a rounded square, a title and subtitle, and either a checkmark
/// (granted) or an "Enable" pill.
private struct PermissionRow: View {
    let icon: String
    let title: String
    let detail: String
    let granted: Bool
    let action: () -> Void
    /// Offers the app's icon to drag into the list System Settings shows, which is easier than finding the app
    /// with its + button. Only from a packaged app (`swift run` has no bundle to drag), and only before macOS 27.3,
    /// whose lists take no dropped app (#294).
    var draggable = false

    var body: some View {
        HStack(spacing: 14) {
            RoundedRectangle(cornerRadius: 10, style: .continuous)
                .fill(Color.primary.opacity(0.06))
                .frame(width: 40, height: 40)
                .overlay(Image(systemName: icon))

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
                if draggable && Bundle.main.bundleURL.pathExtension == "app" && !PermissionGuide.choosesApps() {
                    AppIconDragSource()
                        .frame(width: 28, height: 28)
                        .help(tr("Drag into the list in System Settings. macOS asks for your password, then adds OpenVoice.",
                                 "拖到系统设置的列表中。macOS 会要求输入密码，然后加入 OpenVoice。"))
                }
                Button(tr("Enable", "开启"), action: action)
                    .buttonStyle(OutlinePillButtonStyle())
            }
        }
    }
}

/// One dot per stage; the current one is a wider filled capsule.
private struct StepDots: View {
    let current: Int
    let total: Int

    var body: some View {
        HStack(spacing: 6) {
            ForEach(0..<total, id: \.self) { step in
                if step == current {
                    Capsule().fill(Color.accentColor).frame(width: 18, height: 6)
                } else {
                    Circle().fill(Color.secondary.opacity(0.3)).frame(width: 6, height: 6)
                }
            }
        }
    }
}
