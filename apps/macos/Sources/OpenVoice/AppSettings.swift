import Foundation

/// The app's own UI language, independent of the Mac's system language.
/// See `tr(_:_:)` in Localization.swift.
enum AppLanguage: String, CaseIterable, Identifiable {
    case english
    case chinese

    var id: String { rawValue }

    var displayName: String {
        switch self {
        case .english: return "English"
        case .chinese: return "中文"
        }
    }
}

/// Which speech model recognises what you say (`options.speed`): the full
/// one, or the host's smaller 4-bit one, which answers sooner.
enum SpeechSpeed: String {
    case accurate
    case fast

    /// The user's choice, readable off the main actor like SpeechModel.chosen.
    nonisolated static var chosen: SpeechSpeed {
        SpeechSpeed(rawValue: UserDefaults.standard.string(forKey: "speechSpeed") ?? "") ?? .accurate
    }
}

/// What Summary pastes (`options.form`).
enum SummaryForm: String, CaseIterable, Identifiable {
    case paragraph
    case bullets

    var id: String { rawValue }

    @MainActor var label: String {
        switch self {
        case .paragraph: return tr("A paragraph", "一段话")
        case .bullets: return tr("Bullet points", "要点列表")
        }
    }
}

/// When Transcribe and Translate put text at the cursor.
enum InsertMode: String {
    /// Each sentence as it ends.
    case asYouSpeak
    /// The whole session once, after a second tap of the hotkey.
    case afterConfirm
}

/// User settings, persisted in UserDefaults. One shared instance, observed
/// by the views that show them, and used only on the main actor.
@MainActor
final class AppSettings: ObservableObject {
    static let shared = AppSettings()

    @Published var appLanguage: AppLanguage {
        didSet { UserDefaults.standard.set(appLanguage.rawValue, forKey: Keys.appLanguage) }
    }

    /// The host: the one inside the app (HostSupervisor), or one already
    /// running here, such as one started from the sources. Always on this
    /// Mac, so audio never leaves it.
    nonisolated static let hostURL = URL(string: "http://127.0.0.1:8765")!

    /// CFBundleShortVersionString (build-app.sh), shown in the menu bar's
    /// About OpenVoice panel, and sent to the host so /v1/health reports it
    /// too (issue #218). "0.1.0" for `swift run`, which has no Info.plist.
    nonisolated static let appVersion = Bundle.main.infoDictionary?["CFBundleShortVersionString"] as? String ?? "0.1.0"

    /// The key that starts and stops dictation. Left Option by default:
    /// every Mac keyboard has one.
    @Published var transcribeHotkey: HotkeyOption {
        didSet { UserDefaults.standard.set(transcribeHotkey.rawValue, forKey: Keys.transcribeHotkey) }
    }

    /// The key that starts and stops Translate. Left Command by default:
    /// a tap on its own (see HotkeyMonitor) never collides with ⌘ shortcuts.
    @Published var translateHotkey: HotkeyOption {
        didSet { UserDefaults.standard.set(translateHotkey.rawValue, forKey: Keys.translateHotkey) }
    }

    /// What Translate translates into: an `output_language` code from
    /// LanguagePreset.
    /// The key that starts and stops Agent. Left Control by default.
    @Published var respondHotkey: HotkeyOption {
        didSet { UserDefaults.standard.set(respondHotkey.rawValue, forKey: Keys.respondHotkey) }
    }

    /// Whether Agent, started with text selected in another app, rewrites
    /// that text ("shorter", "more formal") and pastes the result over it.
    @Published var editSelection: Bool {
        didSet { UserDefaults.standard.set(editSelection, forKey: Keys.editSelection) }
    }

    /// The key that starts and stops Summary. Right Option by default: a
    /// tap on Shift alone switches input sources in Chinese input methods.
    @Published var summaryHotkey: HotkeyOption {
        didSet { UserDefaults.standard.set(summaryHotkey.rawValue, forKey: Keys.summaryHotkey) }
    }

    @Published var summaryForm: SummaryForm {
        didSet { UserDefaults.standard.set(summaryForm.rawValue, forKey: Keys.summaryForm) }
    }

    @Published var targetLanguage: String {
        didSet { UserDefaults.standard.set(targetLanguage, forKey: Keys.targetLanguage) }
    }

    /// How long a pause ends a sentence: the host's `vad.end_silence_ms`.
    /// Shorter pastes sooner but can cut a slow speaker off mid-sentence.
    @Published var endSilenceMs: Int {
        didSet { UserDefaults.standard.set(endSilenceMs, forKey: Keys.endSilenceMs) }
    }

    /// Whether the permissions walkthrough was closed once; until then it
    /// opens at launch.
    /// Whether History keeps what was dictated. Off by default: like the
    /// host, the app stores nothing unless asked to.
    @Published var keepHistory: Bool {
        didSet { UserDefaults.standard.set(keepHistory, forKey: Keys.keepHistory) }
    }

    /// How many days History keeps an entry; 0 keeps it until it is
    /// deleted (the default). History also keeps at most its latest 2000
    /// unpinned entries.
    @Published var historyKeepDays: Int {
        didSet { UserDefaults.standard.set(historyKeepDays, forKey: Keys.historyKeepDays) }
    }

    @Published var hasCompletedOnboarding: Bool {
        didSet { UserDefaults.standard.set(hasCompletedOnboarding, forKey: Keys.hasCompletedOnboarding) }
    }

    /// Whether the three mode hotkeys start and stop listening. Off, modes
    /// are started from the menu bar dropdown and stopped with the card's
    /// Stop button (or Esc). On by default.
    @Published var useHotkeys: Bool {
        didSet { UserDefaults.standard.set(useHotkeys, forKey: Keys.useHotkeys) }
    }

    /// Whether the model servers keep running after the app quits, so the
    /// next launch uses them instead of loading them again (#212). Off by
    /// default: they hold several GB of memory until logout.
    @Published var keepModelsLoaded: Bool {
        didSet { UserDefaults.standard.set(keepModelsLoaded, forKey: Keys.keepModelsLoaded) }
    }

    nonisolated static func keepModelsLoaded(in defaults: UserDefaults) -> Bool {
        defaults.bool(forKey: Keys.keepModelsLoaded)
    }

    /// Whether Transcribe pastes what was said cleaned up (fillers,
    /// stutters and self-corrections removed) or word for word. On by
    /// default: clean-up is what Listen promises.
    /// Holding a hotkey talks while it is held (push-to-talk). Off by
    /// default: ⌘, a default hotkey, is often held before a shortcut.
    @Published var holdToTalk: Bool {
        didSet { UserDefaults.standard.set(holdToTalk, forKey: Keys.holdToTalk) }
    }

    @Published var insertMode: InsertMode {
        didSet { UserDefaults.standard.set(insertMode.rawValue, forKey: Keys.insertMode) }
    }

    @Published var cleanUp: Bool {
        didSet { UserDefaults.standard.set(cleanUp, forKey: Keys.cleanUp) }
    }

    /// Whether a question spoken to Agent goes into the Agent window's box,
    /// to check and edit before it is asked, instead of being asked at once.
    /// Off by default.
    @Published var agentDraft: Bool {
        didSet { UserDefaults.standard.set(agentDraft, forKey: Keys.agentDraft) }
    }

    /// Used only when the host has the fast model (HostStatus.fastAvailable).
    @Published var speechSpeed: SpeechSpeed {
        didSet {
            UserDefaults.standard.set(speechSpeed.rawValue, forKey: Keys.speechSpeed)
            if speechSpeed != oldValue { HostSupervisor.shared.applySpeed() }
        }
    }

    /// The speech model on this Mac (Model tab); changing it swaps the server.
    @Published var speechModel: SpeechModel {
        didSet {
            guard speechModel != oldValue else { return }
            UserDefaults.standard.set(speechModel.rawValue, forKey: SpeechModel.defaultsKey)
            HostSupervisor.shared.applySpeechModel()
        }
    }

    /// What runs Qwen3-ASR (Model tab); changing it restarts the speech servers.
    @Published var speechRuntime: SpeechRuntime {
        didSet {
            guard speechRuntime != oldValue else { return }
            UserDefaults.standard.set(speechRuntime.rawValue, forKey: SpeechRuntime.defaultsKey)
            HostSupervisor.shared.applySpeechModel()
        }
    }

    /// Which host the app runs (Settings, #318); changing it restarts the
    /// host once no session is running.
    @Published var hostImplementation: HostImplementation {
        didSet {
            guard HostSupervisor.appliesChoice(hostImplementation, was: oldValue,
                                               fellBack: HostSupervisor.shared.rustHostFellBack) else { return }
            UserDefaults.standard.set(hostImplementation.rawValue, forKey: HostImplementation.defaultsKey)
            HostSupervisor.shared.applyHostImplementation()
        }
    }

    /// Labs: the talk window (TalkChat). Its models run in one worker of their own while this is on
    /// (HostSupervisor.carrying). Off by default.
    @Published var agentTalk: Bool {
        didSet {
            UserDefaults.standard.set(agentTalk, forKey: Keys.agentTalk)
            guard agentTalk != oldValue else { return }
            if !agentTalk { TalkChat.shared.close() }  // ends a talk, and its open microphone
            HostSupervisor.shared.applyTalk()
        }
    }

    /// What holds the talks (Model tab), and where its server is if it is a live model.
    @Published var talkModel: TalkModel {
        didSet {
            guard talkModel != oldValue else { return }
            UserDefaults.standard.set(talkModel.rawValue, forKey: Keys.talkModel)
            talkAddress = talkModel.address  // every model has its own, so this applies both
        }
    }
    @Published var talkAddress: String {
        didSet {
            guard talkAddress != oldValue else { return }
            UserDefaults.standard.set(talkAddress, forKey: Keys.talkAddress)
            guard agentTalk else { return }
            TalkChat.shared.end()  // the host restarts with the other model
            HostSupervisor.shared.applyTalk()
        }
    }

    /// Labs: Agent operating Mac apps (Settings → Labs). Off by default.
    @Published var computerUse: ComputerUseSettings {
        didSet {
            UserDefaults.standard.set(try? JSONEncoder().encode(computerUse), forKey: Keys.computerUse)
            // The engine path is applied when committed (Settings → Labs), not on each keystroke.
            if computerUse.enabled != oldValue.enabled { HostSupervisor.shared.applyNotesAndTools() }
        }
    }

    /// The host's accepted range and default for `vad.end_silence_ms`.
    static let endSilenceRange = 200...2000
    static let defaultEndSilenceMs = 512

    private enum Keys {
        static let appLanguage = "appLanguage"
        static let transcribeHotkey = "transcribeHotkey"
        static let translateHotkey = "translateHotkey"
        static let respondHotkey = "respondHotkey"
        static let editSelection = "editSelection"
        static let summaryHotkey = "summaryHotkey"
        static let summaryForm = "summaryForm"
        static let targetLanguage = "outputLanguage"
        static let endSilenceMs = "endSilenceMs"
        static let hasCompletedOnboarding = "hasCompletedOnboarding"
        static let keepHistory = "keepHistory"
        static let historyKeepDays = "historyKeepDays"
        static let speechSpeed = "speechSpeed"
        static let cleanUp = "cleanUp"
        static let useHotkeys = "useHotkeys"
        static let keepModelsLoaded = "keepModelsLoaded"
        static let holdToTalk = "holdToTalk"
        static let insertMode = "insertMode"
        static let agentDraft = "agentDraft"
        static let agentTalk = "agentTalk"
        static let talkModel = "talkModel"
        static let talkAddress = "talkAddress"
        static let computerUse = "computerUse"
    }

    private init() {
        let defaults = UserDefaults.standard
        appLanguage = AppLanguage(rawValue: defaults.string(forKey: Keys.appLanguage) ?? "") ?? .english
        let transcribe = HotkeyOption(rawValue: defaults.string(forKey: Keys.transcribeHotkey) ?? "") ?? .leftOption
        let translate = Self.free(HotkeyOption(rawValue: defaults.string(forKey: Keys.translateHotkey) ?? "") ?? .leftCommand,
                                  taken: [transcribe])
        transcribeHotkey = transcribe
        translateHotkey = translate
        let respond = Self.free(HotkeyOption(rawValue: defaults.string(forKey: Keys.respondHotkey) ?? "") ?? .leftControl,
                                taken: [transcribe, translate])
        respondHotkey = respond
        editSelection = defaults.object(forKey: Keys.editSelection) as? Bool ?? true
        summaryHotkey = Self.free(HotkeyOption(rawValue: defaults.string(forKey: Keys.summaryHotkey) ?? "") ?? .rightOption,
                                  taken: [transcribe, translate, respond])
        summaryForm = SummaryForm(rawValue: defaults.string(forKey: Keys.summaryForm) ?? "") ?? .paragraph
        targetLanguage = defaults.string(forKey: Keys.targetLanguage) ?? LanguagePreset.defaultCode
        let stored = defaults.object(forKey: Keys.endSilenceMs) as? Int ?? Self.defaultEndSilenceMs
        endSilenceMs = min(max(stored, Self.endSilenceRange.lowerBound), Self.endSilenceRange.upperBound)
        hasCompletedOnboarding = defaults.bool(forKey: Keys.hasCompletedOnboarding)
        keepHistory = defaults.bool(forKey: Keys.keepHistory)
        historyKeepDays = max(0, defaults.integer(forKey: Keys.historyKeepDays))
        cleanUp = defaults.object(forKey: Keys.cleanUp) as? Bool ?? true
        useHotkeys = defaults.object(forKey: Keys.useHotkeys) as? Bool ?? true
        keepModelsLoaded = Self.keepModelsLoaded(in: defaults)
        holdToTalk = defaults.bool(forKey: Keys.holdToTalk)
        insertMode = InsertMode(rawValue: defaults.string(forKey: Keys.insertMode) ?? "") ?? .asYouSpeak
        agentDraft = defaults.bool(forKey: Keys.agentDraft)
        agentTalk = defaults.bool(forKey: Keys.agentTalk)
        let talks = TalkModel(rawValue: defaults.string(forKey: Keys.talkModel) ?? "") ?? .builtIn
        talkModel = talks
        talkAddress = defaults.string(forKey: Keys.talkAddress).flatMap(talks.checked) ?? talks.address
        speechSpeed = SpeechSpeed(rawValue: defaults.string(forKey: Keys.speechSpeed) ?? "") ?? .accurate
        speechModel = SpeechModel.chosen
        speechRuntime = SpeechRuntime.chosen
        hostImplementation = HostImplementation.chosen
        computerUse = defaults.data(forKey: Keys.computerUse).flatMap { try? JSONDecoder().decode(ComputerUseSettings.self, from: $0) } ?? ComputerUseSettings()
    }

    /// `wanted`, unless another hotkey has it: then the first key no other
    /// hotkey has. A default can collide with a key saved before that
    /// default existed, and one key can't start two modes.
    nonisolated static func free(_ wanted: HotkeyOption, taken: [HotkeyOption]) -> HotkeyOption {
        guard taken.contains(wanted) else { return wanted }
        return HotkeyOption.allCases.first { !taken.contains($0) } ?? wanted
    }

    /// The other modes' hotkeys, by mode name: HotkeyField uses this so one
    /// key can't be recorded for two modes. Shared by Settings and Onboarding.
    func otherHotkeys(than mode: DictationMode) -> [String: HotkeyOption] {
        let all: [DictationMode: HotkeyOption] = [.transcribe: transcribeHotkey, .translate: translateHotkey,
                                                  .respond: respondHotkey, .summarize: summaryHotkey]
        return Dictionary(uniqueKeysWithValues: all.filter { $0.key != mode }.map { ($0.key.label, $0.value) })
    }
}
