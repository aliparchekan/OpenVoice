import AppKit
import Darwin

/// Runs what the app carries (scripts/bundle-host.sh, bundle-runtime.sh):
/// the host on `AppSettings.hostURL` and the model servers it uses, as
/// host/workers/start_local.sh starts them. Each is started at launch,
/// started again if it exits, and stopped when the app quits (the model
/// servers stay with Keep models loaded after quitting: KeptModels); one already
/// answering on its port, such as one started by hand, is used instead, the
/// host only once it shows it is an OpenVoice host.
@MainActor
final class HostSupervisor: ObservableObject {
    static let shared = HostSupervisor()

    enum Service: String, CaseIterable, Identifiable {
        case host, asr, asrFast, llm
        /// The embedding model for notes folders, run only while notes are on.
        case embed
        /// The talk window's worker (host/workers/mlx_agent.py): the voice, with
        /// the fast speech and text models in the same process (`carrying`).
        case voice

        var id: String { rawValue }
        var port: Int {
            switch self {
            case .host: AppSettings.hostURL.port ?? 8765
            case .asr: 8100
            case .asrFast: 8103
            case .llm: 8101
            case .embed: 8106
            case .voice: 8107
            }
        }
        @MainActor var label: String {
            switch self {
            case .host: tr("Host", "Host")
            case .asr: tr("Speech model", "语音模型")
            case .asrFast: tr("Fast speech model", "快速语音模型")
            case .llm: tr("Text model", "文本模型")
            case .embed: tr("Notes model", "笔记模型")
            case .voice: tr("Voice model", "语音输出模型")
            }
        }
        var logURL: URL { HostSupervisor.logDirectory.appending(path: "\(rawValue).log") }
        /// Loading a model takes a minute or more; the host, a few seconds.
        var readyTimeout: Duration { self == .host ? .seconds(30) : .seconds(300) }
    }

    enum State: Equatable {
        case off
        case starting
        /// Started by the app, and answering.
        case running
        /// Already answering on the port, not started by the app.
        case external
        /// Its model isn't on this Mac yet.
        case notDownloaded
        /// Its model is being downloaded (download(_:)); `downloads` has the progress.
        case downloading
        /// The fast speech model is being installed (installFastModel).
        case installing
        case failed(String)
    }

    @Published private(set) var states: [Service: State] = [:]

    /// The talk window is on and its three models are on this Mac: one worker runs the voice, the fast speech model
    /// and the text model, and the last two don't run on their own. Side by side, the servers slowed each other down.
    @Published private(set) var carrying = false

    private static var canCarry: Bool {
        AppSettings.shared.agentTalk && AppSettings.shared.talkModel == .builtIn && bundledRuntime != nil && missingForTalk == nil
    }

    /// The first of the talk window's models that isn't on this Mac, by name. The chosen speech model can be another
    /// one (Cohere), and then nothing else says that Qwen3-ASR is missing.
    static var missingForTalk: String? {
        bundledRuntime == nil || AppSettings.shared.talkModel != .builtIn ? nil : missingForTalk(isDownloaded)
    }

    nonisolated static func missingForTalk(_ isDownloaded: (String) -> Bool) -> String? {
        [(SpeechModel.qwen.repo, SpeechModel.qwen.name), (textModel, "Qwen3 4B Instruct"), (voiceModel, "Qwen3 TTS 0.6B")]
            .first { !isDownloaded($0.0) }?.1
    }

    /// The process that answers for `service` now.
    func server(of service: Service) -> Service { Self.server(of: service, carrying: carrying) }

    nonisolated static func server(of service: Service, carrying: Bool) -> Service {
        carrying && (service == .asrFast || service == .llm) ? .voice : service
    }

    /// A model download's bytes so far and in all; `total` is 0 until known.
    struct Transfer: Equatable { var done: Int64 = 0, total: Int64 = 0 }
    @Published private(set) var downloads: [Service: Transfer] = [:]
    /// The host's state.
    var state: State { states[.host] ?? .off }
    /// Whether the app may send audio to `AppSettings.hostURL`: only to an
    /// OpenVoice host, never to another program on the port.
    var hostIsUsable: Bool { state == .running || state == .external }
    /// The connected host can differ from the selected one after a fallback
    /// or when a server is already answering on the port.
    @Published private(set) var translationPairs: [String: Set<String>] = [:]

    /// Why a session can't start yet: one of the models it needs is still
    /// loading, isn't downloaded, or couldn't start.
    enum Wait: Equatable {
        case loading(Service), notDownloaded(Service), failed(Service)
    }

    /// The model servers a session in `mode` needs. Transcribe needs only
    /// speech: if clean-up can't run, the host pastes the words as recognized.
    /// Translate and Agent need the text model too, or nothing is pasted.
    /// A stage the user sent to another server (`elsewhere`) needs no model here. With only the fast
    /// model running (`fastOnly`), it answers either speed.
    nonisolated static func needed(for mode: DictationMode, fast: Bool, fastOnly: Bool = false,
                                   elsewhere: Set<Stage> = []) -> [Service] {
        let speech: [Service] = elsewhere.contains(.asr) ? [] : [fast || fastOnly ? .asrFast : .asr]
        let text = mode != .transcribe && !elsewhere.contains(mode == .translate ? .mt : .llm)
        return speech + (text ? [.llm] : [])
    }

    /// The first of `needed` that isn't ready in `states`, and why; nil when
    /// all are. A model the app doesn't run (`off`: no runtime inside, or one
    /// already running, `external`) is the host's to report. While the speed is
    /// `switching`, the speech server may be stopped under a session.
    nonisolated static func wait(for needed: [Service], in states: [Service: State], switching: Bool = false) -> Wait? {
        for service in needed {
            if switching, [.asr, .asrFast, .voice].contains(service) { return .loading(service) }
            switch states[service] {
            case .starting?: return .loading(service)
            case .notDownloaded?, .downloading?, .installing?: return .notDownloaded(service)
            case .failed?: return .failed(service)
            default: continue
            }
        }
        return nil
    }

    /// Whether a session in `mode` must wait, and why.
    func wait(for mode: DictationMode, fast: Bool) -> Wait? {
        wait(for: Self.needed(for: mode, fast: fast, fastOnly: Self.fastOnly(),
                              elsewhere: Set(StageEndpoints.shared.endpoints.keys)))
    }

    /// Whether something that needs `services` must wait, and why.
    func wait(for services: [Service]) -> Wait? {
        // When leaving Talk the standalone LLM may not even be starting yet.
        if changingTalkServers && services.contains(.llm) { return .loading(.llm) }
        return Self.wait(for: services.map(server(of:)), in: states, switching: switchingSpeed)
    }

    /// Why a task can't run in the Mac's apps now: with the text model off this Mac, computer use stays on the
    /// local one (StageEndpoints.environment), which may be missing or loading. Agent then only answers.
    var computerUseWait: Wait? {
        Self.computerUseWait(StageEndpoints.shared.endpoints, in: states, text: server(of: .llm))
    }

    nonisolated static func computerUseWait(_ endpoints: [Stage: StageEndpoint], in states: [Service: State],
                                            text: Service = .llm) -> Wait? {
        StageEndpoints.waitsForTheLocalTextModel(.cua, endpoints) ? wait(for: [text], in: states) : nil
    }

    /// Whether any model server is loading its model, for the menu bar.
    var loadingModels: Bool { states.contains { $0.key != .host && $0.value == .starting } }

    nonisolated static let logDirectory = FileManager.default.homeDirectoryForCurrentUser.appending(path: "Library/Logs/OpenVoice")
    /// The models the app builds itself (the fast speech model).
    nonisolated static let modelDirectory = FileManager.default.homeDirectoryForCurrentUser
        .appending(path: "Library/Application Support/OpenVoice/models")

    /// The bundled host (with the Python everything runs on), if this build has one.
    nonisolated static var bundledHost: URL? {
        guard let dir = Bundle.main.resourceURL?.appending(path: "host"),
              FileManager.default.isExecutableFile(atPath: dir.appending(path: "python/bin/python3").path)
        else { return nil }
        return dir
    }

    /// The bundled Rust host (#318), if this build carries one, beside the
    /// Python host or on its own (OPENVOICE_WITH_RUST_HOST=1).
    nonisolated static var bundledRustHost: URL? {
        guard let file = Bundle.main.resourceURL?.appending(path: "rust-host/openvoice-host"),
              FileManager.default.isExecutableFile(atPath: file.path)
        else { return nil }
        return file
    }

    /// The bundled model runtime's packages, if this build has them.
    nonisolated static var bundledRuntime: URL? {
        guard bundledHost != nil, let dir = Bundle.main.resourceURL?.appending(path: "runtime/site-packages"),
              FileManager.default.fileExists(atPath: dir.appending(path: "vllm").path)
        else { return nil }
        return dir
    }

    /// The python of the computer-use engine in the app (scripts/bundle-host.sh), if this build has it.
    nonisolated static let bundledEngine: String? = engine(in: bundledHost)

    nonisolated static func engine(in host: URL?) -> String? {
        guard let host else { return nil }
        let lib = host.appending(path: "python/lib")
        let found = (try? FileManager.default.contentsOfDirectory(atPath: lib.path))?.contains {
            FileManager.default.fileExists(atPath: lib.appending(path: "\($0)/site-packages/computer_use").path)
        }
        return found == true ? host.appending(path: "python/bin/python3").path : nil
    }

    private var processes: [Service: Process] = [:]
    private var installer: Process?
    private var downloaders: [Service: Process] = [:]
    private var exits: [Service: [Date]] = [:]
    /// Model servers a previous launch left running (KeptModels), used as if started now.
    private var adopted: [Service: pid_t] = [:]
    /// What the last quit kept, until each is adopted at launch.
    private var kept: [Service: pid_t] = [:]
    /// What the running host was started with from NotesAndTools: its
    /// environment, and the MCP servers file it read.
    private var hostSettings: NotesAndTools.HostFiles?
    /// A dictation or Agent session is running: a restart would cut it off,
    /// so a settings change waits for it to end (`inUse`).
    @Published private(set) var sessionRunning = false
    /// A Notes & tools or computer-use change waits for the session to end.
    @Published private(set) var restartPending = false
    /// Which host runs now, when the app started it.
    @Published private(set) var runningHost: HostImplementation?
    /// The Rust host kept stopping, so this launch runs the Python host
    /// instead; cleared when the user picks a host again.
    @Published private(set) var rustHostFellBack = false

    /// Some host is bundled: the Python one, the Rust one or both.
    nonisolated static var hasBundledHost: Bool { bundledHost != nil || bundledRustHost != nil }

    /// Both hosts are bundled, so Settings offers the choice and the Python
    /// host can take over from the Rust one.
    nonisolated static var canChooseHost: Bool { bundledHost != nil && bundledRustHost != nil }

    /// The host to start: Rust when chosen and bundled, unless it kept
    /// stopping; in a build with only the Rust host, always Rust.
    var wantedHost: HostImplementation {
        if let inputs { return inputs.host }
        return Self.host(chosen: HostImplementation.chosen, rustBundled: Self.bundledRustHost != nil,
                         pythonBundled: Self.bundledHost != nil, fellBack: rustHostFellBack)
    }

    /// Whether a pick in Settings restarts the host: a change, or Rust
    /// picked again after it fell back to Python, which retries it (#327).
    nonisolated static func appliesChoice(_ chosen: HostImplementation, was old: HostImplementation,
                                          fellBack: Bool) -> Bool {
        chosen != old || (fellBack && chosen == .rust)
    }

    nonisolated static func host(chosen: HostImplementation, rustBundled: Bool, pythonBundled: Bool = true,
                                 fellBack: Bool) -> HostImplementation {
        if rustBundled && !pythonBundled { return .rust }
        return chosen == .rust && rustBundled && !fellBack ? .rust : .python
    }
    /// A speed change (or the fast model's install) waits for the session to end: it stops a speech server.
    private var speedPending = false
    /// So does turning the talk window on or off (applyTalk).
    private var talkPending = false
    private var changingTalkServers = false
    /// Speed and speech-model switches, run one at a time: two at once could start 8100 twice (#321 review).
    private let switches = SerialTasks()
    /// One speech server is stopping and the other starting: no session starts (`wait`).
    var switchingSpeed: Bool { switches.busy }
    /// Whether the text model the app runs, or the last quit kept, was started for computer use (textModelArguments).
    private var textModelForComputerUse = false

    /// A typed question is being answered. As with a session, a restart would cut it off, and with it a computer-use
    /// task that has already changed something.
    private(set) var isAnswering = false
    /// Restarts wait while a session runs or a typed question is answered; the end of one does not end the other.
    var inUse: Bool { sessionRunning || isAnswering }
    /// The running host still holds an app approval that was taken back: it starts again.
    private var holdsRemovedApproval = false

    func sessionStarted() { sessionRunning = true }

    func sessionEnded() {
        sessionRunning = false
        applyPending()
    }

    func askStarted() { isAnswering = true }

    func askEnded() {
        isAnswering = false
        applyPending()
    }

    func approvalRemoved() {
        guard processes[.host] != nil else { return }
        holdsRemovedApproval = true
        applyNotesAndTools()
    }

    private func applyPending() {
        guard !inUse else { return }
        if talkPending { applyTalk() }
        // Both switches reconcile Host settings after the model changes.
        if speedPending { applySpeed() } else if restartPending && !talkPending { applyNotesAndTools() }
    }

    /// The tests' stand-in for restarts: told which service would restart.
    private var restarting: ((Service) -> Void)?

    /// In-memory launch inputs for the restart recorder. Model processes in
    /// these tests represent old servers that the new selection retires.
    @MainActor final class TestInputs {
        var files = NotesAndTools.HostFiles()
        var host = HostImplementation.rust
        var talk = false
        var computerUse = false
        fileprivate(set) var lastLaunch: NotesAndTools.HostFiles?
    }
    private var inputs: TestInputs?

    init(inputs: TestInputs = TestInputs(), external: Bool = false, retiring: [Service] = [],
         restarting: @escaping (Service) -> Void) {
        self.inputs = inputs
        self.restarting = restarting
        states[.host] = external ? .external : .running
        guard !external else { return }
        carrying = inputs.talk
        processes[.host] = Process()
        runningHost = inputs.host
        hostSettings = notesAndToolsSettings()
        for service in retiring {
            processes[service] = Process()
            states[service] = .running
        }
    }

    private init() {
        NotificationCenter.default.addObserver(forName: NSApplication.willTerminateNotification, object: nil, queue: .main) { _ in
            MainActor.assumeIsolated { HostSupervisor.shared.stop() }
        }
    }

    /// Starts everything this build carries; a build without the host only
    /// looks for one already running.
    func start() {
        guard processes.isEmpty else { return }
        let last = AppSettings.shared.keepModelsLoaded ? KeptModels.load() : nil
        KeptModels.remove()
        kept = Self.stillOurs(Dictionary(uniqueKeysWithValues: (last?.servers ?? [:]).compactMap { name, pid in
            Service(rawValue: name).map { ($0, pid) }
        }), ours: Set(Self.ourPythons()))
        textModelForComputerUse = last?.computerUse ?? false
        Self.stopLeftovers(sparing: Set(kept.values))
        exits = [:]
        carrying = Self.canCarry
        // One after the other: a server the last quit kept for the other speed stops before this one's model loads.
        let speech = speechOrder
        speech.forEach { states[$0] = .starting }
        // Kept from before the talk window was turned on or off: stopped before what replaces it loads the same models.
        let replaced = [Service.asrFast, .llm, .voice].filter { kept[$0] != nil && launch($0) == .notNeeded }
        let freed = Task { for service in replaced { await start(service) } }
        Task {
            await freed.value
            for service in speech { await start(service) }
        }
        for service in Service.allCases where !speech.contains(service) && !replaced.contains(service) {
            Task {
                if service != .host { await freed.value }
                await start(service)
            }
        }
    }

    /// Stops what the app started, and anything left of it (vLLM's engine
    /// processes, a download). It runs as the app quits, so it doesn't wait:
    /// every process on the app's Python is asked to stop, and a small shell
    /// that outlives the app kills what still runs 2 s later. The next launch
    /// clears anything left (stopLeftovers). With Keep models loaded after
    /// quitting, the model servers stay, and the next launch uses them.
    func stop() {
        var keep: [Service: pid_t] = [:]
        if AppSettings.shared.keepModelsLoaded {
            for service in [Service.asr, .asrFast, .llm, .embed, .voice] where states[service] == .running {  // one still loading isn't kept
                if let pid = processes[service]?.processIdentifier ?? adopted[service] { keep[service] = pid }
            }
            let servers = Dictionary(uniqueKeysWithValues: keep.map { ($0.key.rawValue, $0.value) })
            try? KeptModels(version: KeptModels.appVersion, servers: servers, computerUse: textModelForComputerUse).save()
        }
        processes = [:]
        downloaders = [:]
        adopted = [:]
        let pids = KeptModels.leftovers(ours: Self.ourPythons(), kept: Set(keep.values), parent: KeptModels.parent(of:))
        pids.forEach { kill($0, SIGTERM) }
        if !pids.isEmpty {
            let killer = Process()
            killer.executableURL = URL(fileURLWithPath: "/bin/sh")
            killer.arguments = ["-c", "sleep 2; kill -9 " + pids.map(String.init).joined(separator: " ") + " 2>/dev/null"]
            try? killer.run()
        }
        for service in Service.allCases where states[service] == .running || states[service] == .starting {
            states[service] = .off
        }
    }

    private enum Launch: Equatable {
        case notBundled, notDownloaded, notNeeded
        case run(executable: URL, arguments: [String], environment: [String: String])
    }

    /// The host's PATH, with Homebrew's folders in front. An app opened from Finder gets only the
    /// system's, and the host runs ffmpeg for compressed uploads (#359).
    nonisolated static func hostPath(_ inherited: String?) -> String {
        let path = inherited ?? "/usr/bin:/bin:/usr/sbin:/sbin"
        let present = path.split(separator: ":").map(String.init)
        return (["/opt/homebrew/bin", "/usr/local/bin"].filter { !present.contains($0) } + [path]).joined(separator: ":")
    }

    /// How to start `service`, as start_local.sh does.
    private func launch(_ service: Service) -> Launch {
        if inputs != nil { return .notNeeded }
        var environment = ProcessInfo.processInfo.environment
        if service == .host {
            guard Self.hasBundledHost else { return .notBundled }
            environment["OPENVOICE_PORT"] = String(service.port)
            environment["OPENVOICE_APP_VERSION"] = AppSettings.appVersion
            environment["PATH"] = Self.hostPath(environment["PATH"])
            let settings = notesAndToolsSettings()
            NotesAndTools.shared.write(settings)
            environment.merge(settings.environment) { _, new in new }
            hostSettings = settings
            // The Rust host reads the same environment (#318); --app takes the model servers from it. It
            // needs no Python, so a build with only the Rust host runs it too.
            if wantedHost == .rust, let rust = Self.bundledRustHost {
                return .run(executable: rust, arguments: ["--app"], environment: environment)
            }
            guard let host = Self.bundledHost else { return .notBundled }
            environment["PYTHONDONTWRITEBYTECODE"] = "1"
            environment["PYTHONPATH"] = host.appending(path: "site-packages").path + ":" + host.appending(path: "src").path
            return .run(executable: host.appending(path: "python/bin/python3"), arguments: ["-s", "-m", "host.sessions"],
                        environment: environment)
        }
        // The model servers run on the bundled Python, so a build with only the Rust host has none.
        guard let host = Self.bundledHost, let runtime = Self.bundledRuntime else { return .notBundled }
        let python = host.appending(path: "python/bin/python3")
        environment["PYTHONDONTWRITEBYTECODE"] = "1"
        var paths = [runtime.path]
        // Models download only when the user asks, with a progress bar (download(_:)), never a silent 7 GB.
        environment["HF_HUB_OFFLINE"] = "1"
        let model: String
        var extra: [String] = []
        switch service {
        case .host:
            return .notBundled
        case .embed:
            guard NotesAndTools.shared.notesActive else { return .notNeeded }
            model = Self.embedModel
            guard Self.isDownloaded(model) else { return .notDownloaded }
            // Passages are about 800 characters. Left to vLLM's defaults (32,768 tokens), it holds a 21 GB
            // cache and the text model can't start beside it.
            extra = ["--runner", "pooling", "--max-model-len", "2048", "--kv-cache-memory-bytes", "536870912"]
        case .voice:
            guard carrying, let voice = Self.snapshot(Self.voiceModel), let speech = Self.snapshot(SpeechModel.qwen.repo),
                  let text = Self.snapshot(Self.textModel)
            else {
                let wanted = AppSettings.shared.agentTalk && AppSettings.shared.talkModel == .builtIn
                return wanted && !Self.isDownloaded(Self.voiceModel) ? .notDownloaded : .notNeeded
            }
            environment["PYTHONPATH"] = paths.joined(separator: ":")
            return .run(executable: python, arguments: Self.talkArguments(speech: speech.path, text: text.path, voice: voice.path, host: host.path,
                                                                          computerUse: AppSettings.shared.computerUse.enabled),
                        environment: environment)
        case .asr, .asrFast:
            // Halves the speech servers' memory (start_local.sh).
            paths.append(host.appending(path: "src/host/workers/mlx_cache_profile").path)
            environment["OPENVOICE_MLX_CACHE_MIB"] = "128"
            if service == .asr {
                let speech = SpeechModel.chosen
                guard let snapshot = Self.snapshot(speech.repo) else { return .notDownloaded }
                guard !Self.fastOnly() else { return .notNeeded }  // the fast model answers for both speeds
                environment["PYTHONPATH"] = paths.joined(separator: ":")
                return .run(executable: python, arguments: Self.speechArguments(speech, snapshot: snapshot.path, host: host.path),
                            environment: environment)
            } else {
                // A Cohere model is faster than the fast model already; the host is told there is none.
                // With Accurate chosen it doesn't run either: one speech model in memory, not two.
                guard !SpeechModel.chosen.isCohere, SpeechSpeed.chosen == .fast, server(of: .asrFast) == .asrFast
                else { return .notNeeded }
                if SpeechRuntime.chosen == .mlx {
                    guard let snapshot = Self.snapshot(SpeechModel.qwen.repo) else { return .notDownloaded }
                    environment["PYTHONPATH"] = paths.joined(separator: ":")
                    return .run(executable: python, arguments: Self.fastSpeechArguments(snapshot: snapshot.path, host: host.path),
                                environment: environment)
                }
                guard FileManager.default.fileExists(atPath: Self.fastModel.appending(path: "model.safetensors").path)
                else { return .notDownloaded }
                model = Self.fastModel.path
                extra = ["--served-model-name", Self.fastName]
            }
        case .llm:
            guard server(of: .llm) == .llm else { return .notNeeded }
            model = Self.textModel
            guard Self.isDownloaded(model) else { return .notDownloaded }
            extra = Self.textModelArguments(computerUse: AppSettings.shared.computerUse.enabled)
        }
        environment["PYTHONPATH"] = paths.joined(separator: ":")
        return .run(executable: python, arguments: ["-s", "-m", "vllm.entrypoints.cli.main", "serve", model,
                                "--host", "127.0.0.1", "--port", String(service.port)] + extra,
                    environment: environment)
    }

    /// The local text model's settings, as start_local.sh's. A computer-use task never prunes its history (so the
    /// server's prefix cache keeps working), so with computer use on it gets 16,384 tokens and its KV cache grows
    /// with them (vLLM sizes the cache by bytes); the default stays 4,096 tokens and 1 GiB.
    nonisolated static func textModelArguments(computerUse: Bool) -> [String] {
        let tokens = textModelTokens(computerUse: computerUse)
        return ["--max-model-len", String(tokens), "--max-num-seqs", "1",
                "--kv-cache-memory-bytes", String(tokens / 4096 * 1_073_741_824),
                "--enable-auto-tool-choice", "--tool-call-parser", "hermes"]
    }

    nonisolated static func textModelTokens(computerUse: Bool) -> Int { computerUse ? 16384 : 4096 }

    private func start(_ service: Service) async {
        guard inputs == nil else { return }
        guard processes[service] == nil else { return }
        states[service] = .starting
        // Kept by the last quit for the other speed (or by a version that ran both): stopped, not adopted.
        if service != .host, launch(service) == .notNeeded, let pid = kept.removeValue(forKey: service) { await Self.end(pid) }
        // Kept with the context of the other computer-use setting: stopped, and started anew.
        if service == server(of: .llm), textModelForComputerUse != AppSettings.shared.computerUse.enabled,
           let pid = kept.removeValue(forKey: service) { await Self.end(pid) }
        let found = await Self.probe(service)
        if service == .host { translationPairs = found.pairs }
        // Kept by the last quit but not answering: stopped, and started anew.
        if !found.isOurs, let pid = kept.removeValue(forKey: service) { await Self.end(pid) }
        switch found {
        case .ours:
            if let pid = kept.removeValue(forKey: service), kill(pid, 0) == 0 {
                adopted[service] = pid  // left running by the last quit: ours, so it restarts and stops like one
                states[service] = .running
                watch(service, pid)
            } else {
                states[service] = .external
            }
            await HostStatus.shared.refresh()
            return
        case .other:
            states[service] = .failed(tr("Port \(service.port) is used by another program.",
                                         "\(service.port) 端口被其他程序占用。"))
            return
        case .nothing:
            break
        }
        let how = launch(service)
        guard case .run(let executable, let arguments, let environment) = how else {
            states[service] = how == .notDownloaded ? .notDownloaded : .off
            return
        }
        let process = Process()
        process.executableURL = executable
        process.arguments = arguments
        process.environment = environment
        process.currentDirectoryURL = FileManager.default.temporaryDirectory
        let log = Self.openLog(service.logURL)
        process.standardOutput = log
        process.standardError = log
        process.terminationHandler = { exited in
            Task { @MainActor in HostSupervisor.shared.exited(service, exited) }
        }
        do {
            try process.run()
        } catch {
            states[service] = .failed(error.localizedDescription)
            return
        }
        processes[service] = process
        if service == server(of: .llm) { textModelForComputerUse = AppSettings.shared.computerUse.enabled }
        if service == .host {
            runningHost = executable == Self.bundledRustHost ? .rust : .python
            holdsRemovedApproval = false
        }
        let deadline = ContinuousClock.now + service.readyTimeout
        while processes[service] === process && ContinuousClock.now < deadline {
            if await probeReadiness(service, using: Self.probe) {
                await HostStatus.shared.refresh()
                // The host indexes at start-up, likely before this model loaded, then waits minutes to try again.
                if service == .embed { await NotesAndTools.shared.reindex() }
                return
            }
            // Dictation waits on this, and a probe before the port opens is
            // refused at once, so probing often costs next to nothing.
            try? await Task.sleep(for: .milliseconds(100))
        }
        if processes[service] === process {
            states[service] = .failed(tr("It didn't answer in time.", "没有及时响应。"))
        }
    }

    /// A stop or restart can replace the process while the probe is in flight.
    func probeReadiness(_ service: Service, using probe: (Service) async -> Probe) async -> Bool {
        guard let process = processes[service] else { return false }
        let found = await probe(service)
        guard processes[service] === process, found.isOurs else { return false }
        if service == .host { translationPairs = found.pairs }
        states[service] = .running
        return true
    }

    /// An adopted server isn't the app's child, so nothing reports its exit:
    /// looks every 2 s, and starts it again as `exited` does.
    private func watch(_ service: Service, _ pid: pid_t) {
        Task {
            while adopted[service] == pid {
                try? await Task.sleep(for: .seconds(2))
                guard adopted[service] == pid else { return }
                if kill(pid, 0) != 0 {
                    adopted[service] = nil
                    states[service] = .off
                    await start(service)
                    return
                }
            }
        }
    }

    /// Asks `pid` to stop, and kills it if it still runs after 5 s.
    static func end(_ pid: pid_t) async {
        kill(pid, SIGTERM)
        for _ in 0..<50 where kill(pid, 0) == 0 { try? await Task.sleep(for: .milliseconds(100)) }
        if kill(pid, 0) == 0 { kill(pid, SIGKILL) }
    }

    private func exited(_ service: Service, _ exited: Process) {
        guard exited === processes[service] else { return }
        processes[service] = nil
        let now = Date()
        let recent = (exits[service] ?? []).filter { now.timeIntervalSince($0) < 60 } + [now]
        exits[service] = recent
        if service == .host { runningHost = nil }
        guard recent.count < 3 else {
            // When the Rust host keeps stopping, the Python host takes over (#318).
            if service == .host, wantedHost == .rust, Self.bundledHost != nil {
                rustHostFellBack = true
                exits[service] = []
                Task { await start(service) }
                return
            }
            states[service] = .failed(tr("It keeps stopping.", "它反复退出。"))
            return
        }
        Task {
            try? await Task.sleep(for: .seconds(1))
            await start(service)
        }
    }

    /// What the host gets from NotesAndTools, and the stages the user sent to
    /// another server (Model tab, with their keys from the keychain). Writes nothing.
    /// The Mac actions server runs on the bundled Python: a build with only
    /// the Rust host leaves it out.
    private func notesAndToolsSettings() -> NotesAndTools.HostFiles {
        if let inputs { return inputs.files }
        let host = Self.bundledHost
        var files = NotesAndTools.shared.hostFiles(
            python: host?.appending(path: "python/bin/python3").path,
            pythonPath: host.map { $0.appending(path: "site-packages").path + ":" + $0.appending(path: "src").path } ?? "")
        let settings = AppSettings.shared
        files.environment.merge(Self.hostEnvironment(speech: .chosen, fastOnly: Self.fastOnly(), talking: carrying,
                                                     live: settings.agentTalk ? settings.talkModel.hostEnvironment(settings.talkAddress) : [:],
                                                     endpoints: StageEndpoints.shared.environment(),
                                                     computer: AppSettings.shared.computerUse)) { $1 }
        return files
    }

    /// The host's speech settings: the chosen local model's, unless the user
    /// sent speech to another server, whose settings win.
    /// Only one speech server runs: with Accurate the host is told there is no fast one; with Fast both its speech
    /// routes go to the fast one. While `talking`, the one worker has the fast speech model, the text model and the voice.
    nonisolated static func hostEnvironment(speech: SpeechModel, fastOnly: Bool = false, talking: Bool = false,
                                            live: [String: String] = [:],
                                            endpoints: [String: String],
                                            computer: ComputerUseSettings = ComputerUseSettings()) -> [String: String] {
        let speed: [String: String] = speech.isCohere ? [:]
            : fastOnly ? ["OPENVOICE_ASR_URL": "http://127.0.0.1:\(Service.asrFast.port)", "OPENVOICE_ASR_MODEL": fastName]
            : ["OPENVOICE_ASR_FAST_URL": "none"]
        let worker = "http://127.0.0.1:\(Service.voice.port)"
        // Talk has left Labs in the app (D-013), but the host still gives a voice only with OPENVOICE_LABS=1.
        var talk = talking ? ["OPENVOICE_LABS": "1", "OPENVOICE_ASR_FAST_URL": worker, "OPENVOICE_LLM_URL": worker,
                              "OPENVOICE_TTS_URL": worker, "OPENVOICE_TTS_MODEL": voiceModel] : [:]
        if talking, fastOnly { talk["OPENVOICE_ASR_URL"] = worker }
        return speech.hostEnvironment.merging(speed) { $1 }.merging(talk) { $1 }.merging(live) { $1 }.merging(endpoints) { $1 }
            .merging(computer.hostEnvironment(bundled: bundledEngine)) { $1 }
    }

    nonisolated static let fastName = "Qwen3-ASR-1.7B-4bit"

    /// Whether the fast speech model runs instead of the accurate one: Fast chosen for Qwen3-ASR, and it can run
    /// here (on MLX it's built as it loads; on vLLM once installed).
    nonisolated static func fastOnly(speech: SpeechModel = .chosen, speed: SpeechSpeed = .chosen,
                                     runtime: SpeechRuntime = .chosen, installed: Bool = fastInstalled) -> Bool {
        speech == .qwen && speed == .fast && (runtime == .mlx || installed)
    }

    nonisolated static var fastInstalled: Bool {
        FileManager.default.fileExists(atPath: fastModel.appending(path: "model.safetensors").path)
    }

    /// The talk window's one worker, from the downloaded files of its three models.
    nonisolated static func talkArguments(speech: String, text: String, voice: String, host: String,
                                          computerUse: Bool = false) -> [String] {
        ["-s", host + "/src/host/workers/mlx_agent.py", "--asr", speech, "--asr-bits", "4", "--llm", text, "--tts", voice,
         "--port", String(Service.voice.port), "--context", String(textModelTokens(computerUse: computerUse))]
    }

    /// The talk window was turned on or off, or one of its models came or went: what the one worker takes over stops
    /// before it loads the same models, and starts again after it. Waits for a running session to end.
    func applyTalk() {
        talkPending = true
        guard !inUse else { return }
        switches.run { [self] in
            // A typed answer can start while waiting for the previous switch.
            // Leave the request for the last consumer to release, without polling.
            guard talkPending, !inUse else { return }
            talkPending = false
            changingTalkServers = true
            carrying = inputs?.talk ?? Self.canCarry
            let servers: [Service] = [.asrFast, .llm, .voice]
            for service in servers where launch(service) == .notNeeded && (processes[service] != nil || adopted[service] != nil) {
                await restart(service)  // stops it: nothing starts in its place
            }
            for service in servers where Self.needsStart(states[service], hasProcess: processes[service] != nil || adopted[service] != nil) {
                await start(service)
            }
            // A newer Talk edit may have arrived during a stop or probe.
            // Keep admission closed until its topology is reconciled too.
            changingTalkServers = talkPending
            applyNotesAndTools()
        }
    }

    /// How the speech server on port 8100 runs `model`, from its downloaded files:
    /// on host/workers/mlx_asr.py, or Qwen3-ASR on vLLM if the user chose it.
    nonisolated static func speechArguments(_ model: SpeechModel, snapshot: String, host: String,
                                            runtime: SpeechRuntime = .chosen) -> [String] {
        let port = String(Service.asr.port)
        return model.isCohere || runtime == .mlx
            ? ["-s", host + "/src/host/workers/mlx_asr.py", snapshot, "--name", model.served, "--port", port]
            : ["-s", "-m", "vllm.entrypoints.cli.main", "serve", model.repo, "--host", "127.0.0.1", "--port", port]
    }

    /// The fast model on mlx-audio: Qwen3-ASR's own files, its decoder quantized to 4 bits on load.
    nonisolated static func fastSpeechArguments(snapshot: String, host: String) -> [String] {
        ["-s", host + "/src/host/workers/mlx_asr.py", snapshot, "--name", fastName, "--bits", "4",
         "--port", String(Service.asrFast.port)]
    }

    /// The servers that run from `service`'s model files: on MLX the fast model runs from Qwen3-ASR's own,
    /// so it starts when they finish downloading and stops before they are removed.
    nonisolated static func servers(from service: Service, speech: SpeechModel = .chosen,
                                    runtime: SpeechRuntime = .chosen) -> [Service] {
        service == .asr && speech == .qwen && runtime == .mlx ? [.asr, .asrFast] : [service]
    }

    /// The speed was chosen in the Model tab, or the fast model was installed: the server for it starts and the
    /// other stops, so one speech model is in memory, and the host restarts to use it. Waits for a running
    /// session to end, and no session starts until the switch is done.
    func applySpeed() {
        guard !inUse else { speedPending = true; return }
        speedPending = false
        switches.run { [self] in
            guard !inUse else { speedPending = true; return }
            let speech: [Service] = [.asr, .asrFast]
            let steps = Self.speedSteps(running: Set(speech.filter { processes[$0] != nil || adopted[$0] != nil }),
                                        needed: Set(speech.filter { launch($0) != .notNeeded }), states: states)
            for service in steps.stop { await restart(service) }  // stops it: nothing starts in its place
            for service in steps.start { await start(service) }
            applyNotesAndTools()
        }
    }

    /// What a speed switch does: the speech servers running for the other speed stop, then those that should
    /// run start, so two speech models are never loaded at once.
    nonisolated static func speedSteps(running: Set<Service>, needed: Set<Service>,
                                       states: [Service: State]) -> (stop: [Service], start: [Service]) {
        let speech: [Service] = [.asr, .asrFast]
        return (speech.filter { running.contains($0) && !needed.contains($0) },
                speech.filter { !running.contains($0) && needsStart(states[$0], hasProcess: false) })
    }

    /// Whether a server should be started: the app runs none for it, and it isn't on its way or answering.
    nonisolated static func needsStart(_ state: State?, hasProcess: Bool) -> Bool {
        switch state {
        case _ where hasProcess, .starting?, .external?, .installing?, .downloading?, .running?: false
        default: true
        }
    }

    /// The user picked another speech model in the Model tab: its server
    /// takes port 8100 (or it waits for Download), the fast model starts or
    /// stops with it, and the host restarts with the new model's name. The
    /// Model tab offers this only while no session runs.
    func applySpeechModel() {
        cancelDownload(.asr)
        switches.run { [self] in
            for service in speechOrder {
                if processes[service] != nil || adopted[service] != nil {
                    await restart(service)
                } else if states[service] != .external, states[service] != .installing {
                    await start(service)
                }
            }
        }
        applyNotesAndTools()
    }

    private var speechOrder: [Service] {
        Self.switchOrder(runs: Set([Service.asr, .asrFast].filter { if case .run = launch($0) { true } else { false } }))
    }

    /// The speech servers in the order launch, or a model or runtime switch, goes through them: those that won't
    /// run come first, so they have stopped before another model loads.
    nonisolated static func switchOrder(runs: Set<Service>) -> [Service] {
        let speech: [Service] = [.asr, .asrFast]
        return speech.filter { !runs.contains($0) } + speech.filter { runs.contains($0) }
    }

    /// Brings what runs in line with the Notes & tools settings: the host
    /// restarts if it was started with other ones (a few seconds; the models
    /// keep running), once no session is running; and the notes model starts
    /// or stops. A host the app didn't start is left as it is.
    func applyNotesAndTools() {
        guard Self.hasBundledHost || restarting != nil else { return }
        let settings = notesAndToolsSettings()
        restartPending = false
        let deferRestart = inUse || talkPending || changingTalkServers
        // The text model runs with more context while computer use is on: restart it when that changed.
        let text = server(of: .llm)
        if processes[text] != nil || adopted[text] != nil,
           textModelForComputerUse != (inputs?.computerUse ?? AppSettings.shared.computerUse.enabled) {
            if deferRestart {
                restartPending = true
            } else {
                states[text] = .starting
                Task { await restart(text) }
            }
        }
        guard processes[.host] != nil, let running = hostSettings else { return applyNotesModel() }
        // The host rereads the notes file by itself; the rest it reads only when it starts.
        if !Self.sameEnvironment(running.environment, settings.environment) || running.servers != settings.servers
            || (runningHost != nil && runningHost != wantedHost) || holdsRemovedApproval {
            if deferRestart {
                restartPending = true
            } else {
                restartHost(with: settings)
            }
        } else if restarting == nil {
            NotesAndTools.shared.write(settings)
            hostSettings = settings
        }
        applyNotesModel()
    }

    /// Environment values reach the Host as bytes, including opaque model IDs.
    nonisolated static func sameEnvironment(_ lhs: [String: String], _ rhs: [String: String]) -> Bool {
        lhs.mapValues { Data($0.utf8) } == rhs.mapValues { Data($0.utf8) }
    }

    /// The Model tab changed where a stage runs: the host restarts with it,
    /// as for Notes & tools, once no session is running.
    func applyEndpoints() {
        applyNotesAndTools()
    }

    /// The user picked a host in Settings: it replaces the running one, as
    /// for Notes & tools, once no session is running.
    func applyHostImplementation() {
        rustHostFellBack = false
        // A host that failed to start, or kept stopping, has no process to
        // replace: the picked one starts now (#337 review).
        if Self.startsPickedHost(state: states[.host], running: processes[.host] != nil || adopted[.host] != nil) {
            exits[.host] = []
            Task { await start(.host) }
        }
        applyNotesAndTools()
    }

    /// Whether picking a host starts it at once: none of ours runs and the
    /// last one failed. One starting, running elsewhere or off is left alone.
    nonisolated static func startsPickedHost(state: State?, running: Bool) -> Bool {
        guard !running, case .failed = state else { return false }
        return true
    }

    /// Writes the files as it starts the host.
    private func restartHost(with settings: NotesAndTools.HostFiles) {
        // Close admission before yielding to the task that replaces the Host.
        states[.host] = .starting
        guard let restarting else { Task { await restart(.host) }; return }
        hostSettings = settings
        inputs?.lastLaunch = settings
        runningHost = wantedHost
        holdsRemovedApproval = false
        processes[.host] = Process()
        restarting(.host)
        states[.host] = .running
    }

    private func applyNotesModel() {
        guard restarting == nil else { return }
        if NotesAndTools.shared.notesActive {
            if processes[.embed] == nil, adopted[.embed] == nil, ![.starting, .downloading, .external].contains(states[.embed]) {
                Task { await start(.embed) }
            }
        } else {
            stopService(.embed)
        }
    }

    /// Stops `service` and starts it again, with its settings read anew.
    private func restart(_ service: Service) async {
        if let restarting {
            processes[service] = nil
            states[service] = .off
            restarting(service)
            return
        }
        if let pid = adopted.removeValue(forKey: service) {
            states[service] = .starting
            await Self.end(pid)
            exits[service] = []
            return await start(service)
        }
        guard let process = processes.removeValue(forKey: service) else { return }
        states[service] = .starting
        process.terminate()
        // shortcut: waits at most 5 s for a clean stop, then kills; vLLM's engine processes could outlive a kill.
        for _ in 0..<50 where process.isRunning { try? await Task.sleep(for: .milliseconds(100)) }
        if process.isRunning { kill(process.processIdentifier, SIGKILL) }
        exits[service] = []
        await start(service)
    }

    /// Stops one service the app started, or its download, until asked again.
    private func stopService(_ service: Service) {
        cancelDownload(service)
        if let process = processes.removeValue(forKey: service) { process.terminate() }
        if let pid = adopted.removeValue(forKey: service) { kill(pid, SIGTERM) }
        if states[service] != .external { states[service] = .off }
    }

    /// A model's folder on this Mac, chosen or not; `service` runs it when it is the chosen one.
    struct DownloadedModel: Identifiable, Hashable {
        let name: String
        let folder: URL
        let service: Service?
        var id: URL { folder }
    }

    /// The Hugging Face cache, where downloads go.
    nonisolated static let hubDirectory = FileManager.default.homeDirectoryForCurrentUser.appending(path: ".cache/huggingface/hub")

    /// Every model the Model tab offers whose folder is on this Mac, whichever is chosen.
    nonisolated static func downloadedModels(hub: URL = hubDirectory, fast: URL = fastModel,
                                             chosen: SpeechModel = .chosen, runtime: SpeechRuntime = .chosen) -> [DownloadedModel] {
        func cached(_ repo: String) -> URL { hub.appending(path: "models--" + repo.replacingOccurrences(of: "/", with: "--")) }
        let all = SpeechModel.allCases.map { DownloadedModel(name: $0.name, folder: cached($0.repo), service: $0 == chosen ? .asr : nil) }
            // On MLX the fast model runs from Qwen3-ASR's files: the one built for vLLM is only space to free.
            + [runtime == .vllm ? DownloadedModel(name: SpeechModel.qwen.name + " · Fast", folder: fast, service: .asrFast)
                                : DownloadedModel(name: SpeechModel.qwen.name + " · Fast, for vLLM (unused)",
                                                  folder: fast, service: nil),
               DownloadedModel(name: "Qwen3 4B Instruct", folder: cached(textModel), service: .llm),
               DownloadedModel(name: "Qwen3 Embedding 0.6B", folder: cached(embedModel), service: .embed),
               DownloadedModel(name: "Qwen3 TTS 0.6B", folder: cached(voiceModel), service: .voice)]
        return all.filter { FileManager.default.fileExists(atPath: $0.folder.path) }
    }

    /// The files a model takes on disk: its own, and the ones its links point
    /// to, which newer Hugging Face caches keep in a store every model shares
    /// (hub/blobs). Each file counts once.
    nonisolated static func files(of folder: URL) -> Set<URL> {
        var found: Set<URL> = []
        let items = FileManager.default.enumerator(at: folder, includingPropertiesForKeys: [.isRegularFileKey])
        while let item = items?.nextObject() as? URL {
            let file = item.resolvingSymlinksInPath()
            if (try? file.resourceValues(forKeys: [.isRegularFileKey]))?.isRegularFile == true { found.insert(file) }
        }
        return found
    }

    /// The disk space a model takes, the files it links to included.
    nonisolated static func size(of folder: URL) -> Int64 {
        size(of: files(of: folder))
    }

    nonisolated private static func size(of files: Set<URL>) -> Int64 {
        files.reduce(0) { $0 + Int64((try? $1.resourceValues(forKeys: [.totalFileAllocatedSizeKey]))?.totalFileAllocatedSize ?? 0) }
    }

    /// Deletes a model's folder and the files in the shared store that no
    /// other model beside it links to. Returns the bytes freed and whether
    /// the folder is gone.
    nonisolated static func delete(_ folder: URL) -> (freed: Int64, removed: Bool) {
        let files = FileManager.default
        let parent = folder.deletingLastPathComponent().resolvingSymlinksInPath().path + "/"
        let own = folder.resolvingSymlinksInPath().path + "/"
        let others = ((try? files.contentsOfDirectory(at: folder.deletingLastPathComponent(), includingPropertiesForKeys: nil)) ?? [])
            .filter { $0.lastPathComponent != folder.lastPathComponent && $0.lastPathComponent != "blobs" }
            .reduce(into: Set<URL>()) { $0.formUnion(Self.files(of: $1)) }
        let only = Self.files(of: folder).subtracting(others)
        let freed = size(of: only)
        guard (try? files.removeItem(at: folder)) != nil else { return (0, false) }
        // Only store files beside the model folder: a link pointing anywhere else is left alone.
        for file in only where !file.path.hasPrefix(own) && file.path.hasPrefix(parent) {
            try? files.removeItem(at: file)
        }
        return (freed, true)
    }

    /// Whether `model` can be removed: the app runs the servers that use its files or none does, none
    /// is still starting, and nothing is being downloaded or installed for it.
    func canRemove(_ model: DownloadedModel) -> Bool {
        guard let service = model.service else { return true }
        return Self.canRemove(servers: servers(using: service), states: states, installing: installer != nil)
    }

    /// The servers that read `service`'s files: its own, and the talk window's worker.
    private func servers(using service: Service) -> [Service] {
        Self.servers(from: service) + (carrying && [.asr, .llm].contains(service) ? [.voice] : [])
    }

    /// `canRemove` for the servers that run from a model's files: none answers without the app having
    /// started it (its files would go from under it), is downloading, or is being installed from them.
    /// Nor is any still starting: a kept server may be adopted once its probe returns (#219 review).
    nonisolated static func canRemove(servers: [Service], states: [Service: State], installing: Bool) -> Bool {
        servers.allSatisfy { service in
            switch states[service] {
            case .external?, .starting?, .downloading?, .installing?: false
            default: !installing || service != .asr
            }
        }
    }

    /// Deletes `model`, stopping its server first if it runs one; it can be
    /// downloaded (or, the fast model, installed) again. Returns the bytes freed.
    func remove(_ model: DownloadedModel) async -> Int64 {
        guard canRemove(model) else { return 0 }
        let folder = model.folder
        let servers = model.service.map(servers(using:)) ?? []
        let (children, kept) = Self.takeOut(servers, processes: &processes, adopted: &adopted)
        for process in children {
            process.terminate()
            for _ in 0..<50 where process.isRunning { try? await Task.sleep(for: .milliseconds(100)) }
            if process.isRunning { kill(process.processIdentifier, SIGKILL) }
        }
        for pid in kept { await Self.end(pid) }
        // Measuring and deleting gigabytes of files would stall the window.
        let (freed, removed) = await Task.detached { Self.delete(folder) }.value
        for service in servers {
            states[service] = removed ? .notDownloaded : .failed(tr("Couldn't delete \(folder.path).", "无法删除 \(folder.path)。"))
        }
        // Without the local text model, translation may follow the text model (StageEndpoints.environment).
        if model.service == .llm { applyEndpoints() }
        if carrying != Self.canCarry { applyTalk() }
        // Without the fast model, the accurate one answers (`fastOnly`).
        if servers.contains(.asrFast) { applySpeed() }
        await HostStatus.shared.refresh()
        return removed ? freed : 0
    }

    /// Takes `servers` off the app's books before they are stopped, kept ones too, so nothing starts them
    /// again (`exited`, `watch`) while their files are deleted. Returns what is left to stop.
    static func takeOut(_ servers: [Service], processes: inout [Service: Process],
                        adopted: inout [Service: pid_t]) -> (children: [Process], kept: [pid_t]) {
        (servers.compactMap { processes.removeValue(forKey: $0) }, servers.compactMap { adopted.removeValue(forKey: $0) })
    }

    /// Whether the fast speech model can be installed here: the bundled runtime
    /// and the speech model are, it isn't, and no server answers for it.
    var canInstallFastModel: Bool {
        switch states[.asrFast] {
        case .notDownloaded, .failed:
            !SpeechModel.chosen.isCohere && SpeechRuntime.chosen == .vllm && installer == nil && Self.bundledRuntime != nil
                && Self.isDownloaded(SpeechModel.qwen.repo)
                && !FileManager.default.fileExists(atPath: Self.fastModel.appending(path: "model.safetensors").path)
        default:
            false
        }
    }

    /// Installs the fast speech model, built from the speech model as start_local.sh
    /// does (host/workers/quantize_asr.py: its decoder in 4 bits, about a
    /// minute, 2.1 GB), then starts its server.
    func installFastModel() {
        guard canInstallFastModel, installer == nil, let host = Self.bundledHost, let runtime = Self.bundledRuntime,
              let source = Self.snapshot(SpeechModel.qwen.repo) else { return }
        let process = Process()
        process.executableURL = host.appending(path: "python/bin/python3")
        process.arguments = ["-s", host.appending(path: "src/host/workers/quantize_asr.py").path,
                             source.path, Self.fastModel.path, "4"]
        var environment = ProcessInfo.processInfo.environment
        environment["PYTHONPATH"] = runtime.path
        environment["PYTHONDONTWRITEBYTECODE"] = "1"
        process.environment = environment
        let log = Self.openLog(Service.asrFast.logURL)
        process.standardOutput = log
        process.standardError = log
        process.terminationHandler = { done in
            Task { @MainActor in
                let supervisor = HostSupervisor.shared
                supervisor.installer = nil
                supervisor.states[.asrFast] = Self.installEnded(done.terminationStatus)
                if done.terminationStatus == 0 { supervisor.applySpeed() }
            }
        }
        do {
            try process.run()
        } catch {
            states[.asrFast] = .failed(error.localizedDescription)
            return
        }
        installer = process
        states[.asrFast] = .installing
    }

    /// The fast model's state once its install ends: `off` when it worked, so `applySpeed` starts it.
    static func installEnded(_ status: Int32) -> State {
        status == 0 ? .off : .failed(tr("Couldn't install it; see the log.", "安装失败，请查看日志。"))
    }

    /// The Hugging Face model behind a service the user downloads: the
    /// speech and text models (the fast one is installed, installFastModel).
    nonisolated static func downloadable(_ service: Service) -> String? {
        switch service {
        case .asr: SpeechModel.chosen.repo
        case .llm: textModel
        case .embed: embedModel
        case .voice: voiceModel
        case .host, .asrFast: nil
        }
    }

    /// Whether `service`'s model can be downloaded now: this build carries the
    /// runtime to download it with, and it isn't here or downloading.
    func canDownload(_ service: Service) -> Bool {
        guard let model = Self.downloadable(service), downloaders[service] == nil, Self.bundledRuntime != nil
        else { return false }
        return !Self.isDownloaded(model)
    }

    /// Downloads `service`'s model into the Hugging Face cache with the bundled
    /// runtime (host/workers/download_model.py), showing its progress, then
    /// starts its server. Never in the background on its own: the user asks.
    func download(_ service: Service) {
        guard canDownload(service), let model = Self.downloadable(service), let host = Self.bundledHost,
              let runtime = Self.bundledRuntime else { return }
        let process = Process()
        process.executableURL = host.appending(path: "python/bin/python3")
        process.arguments = ["-s", host.appending(path: "src/host/workers/download_model.py").path, model]
        var environment = ProcessInfo.processInfo.environment
        environment["PYTHONPATH"] = runtime.path
        environment["PYTHONDONTWRITEBYTECODE"] = "1"
        environment["HF_HUB_DISABLE_PROGRESS_BARS"] = "1"
        environment.removeValue(forKey: "HF_HUB_OFFLINE")
        process.environment = environment
        let output = Pipe()
        process.standardOutput = output
        process.standardError = Self.openLog(service.logURL)
        output.fileHandleForReading.readabilityHandler = { handle in
            // `progress <done> <total>` lines; the last whole one in each read is enough.
            let text = String(decoding: handle.availableData, as: UTF8.self)
            guard let line = text.split(separator: "\n").last(where: { $0.hasPrefix("progress ") }) else { return }
            let fields = line.split(separator: " ")
            guard fields.count == 3, let done = Int64(fields[1]), let total = Int64(fields[2]) else { return }
            Task { @MainActor in HostSupervisor.shared.downloads[service] = Transfer(done: done, total: total) }
        }
        process.terminationHandler = { finished in
            output.fileHandleForReading.readabilityHandler = nil
            Task { @MainActor in HostSupervisor.shared.downloaded(service, finished) }
        }
        do {
            try process.run()
        } catch {
            states[service] = .failed(error.localizedDescription)
            return
        }
        downloaders[service] = process
        downloads[service] = Transfer()
        states[service] = .downloading
    }

    /// Stops a download; what it got is kept, and the next one goes on from there.
    func cancelDownload(_ service: Service) {
        guard let process = downloaders.removeValue(forKey: service) else { return }
        process.terminate()
        downloads[service] = nil
        states[service] = .notDownloaded
    }

    private func downloaded(_ service: Service, _ finished: Process) {
        guard downloaders[service] === finished else { return }  // cancelled
        downloaders[service] = nil
        downloads[service] = nil
        if finished.terminationStatus == 0, let model = Self.downloadable(service), Self.isDownloaded(model) {
            // One after the other: each MLX worker briefly holds the full weights as it loads. One waiting
            // its turn shows as loading, not as missing.
            let servers = Self.servers(from: service)
            servers.dropFirst().forEach { states[$0] = .starting }
            Task {
                for server in servers { await start(server) }
                if carrying != Self.canCarry { applyTalk() }  // the last of the talk window's three models
            }
        } else {
            states[service] = .failed(tr("The download didn't finish; try again in the Model tab.",
                                         "下载没有完成，请在「模型」标签页重试。"))
        }
    }

    enum Probe: Equatable {
        case nothing, other
        case ours([String: Set<String>])

        var isOurs: Bool {
            if case .ours = self { return true }
            return false
        }

        var pairs: [String: Set<String>] {
            if case .ours(let pairs) = self { return pairs }
            return [:]
        }
    }

    /// What answers on the service's port: for the host, an OpenVoice host
    /// only if its capabilities say so; for a model server, its model list.
    private static func probe(_ service: Service) async -> Probe {
        let url = URL(string: "http://127.0.0.1:\(service.port)/v1/\(service == .host ? "capabilities" : "models")")!
        var request = URLRequest(url: url, timeoutInterval: 1)
        request.cachePolicy = .reloadIgnoringLocalCacheData
        guard let (data, response) = try? await URLSession.shared.data(for: request),
              let status = (response as? HTTPURLResponse)?.statusCode
        else { return .nothing }
        guard status == 200 else { return .other }
        return service == .host ? hostProbe(data) : .ours([:])
    }

    /// Whether `/v1/capabilities` came from an OpenVoice host: a JSON object
    /// with the API contract's version and the modes it serves.
    nonisolated static func hostProbe(_ capabilities: Data) -> Probe {
        guard let object = try? JSONSerialization.jsonObject(with: capabilities) as? [String: Any],
              let contract = object["contract"] as? String, !contract.isEmpty,
              object["modes"] is [String]
        else { return .other }
        // Capabilities list each pair once. Either order is valid.
        var pairs: [String: Set<String>] = [:]
        for pair in object["translation_pairs"] as? [[String]] ?? [] {
            guard pair.count == 2, !pair[0].isEmpty, !pair[1].isEmpty, pair[0] != pair[1] else { continue }
            pairs[pair[0], default: []].insert(pair[1])
            pairs[pair[1], default: []].insert(pair[0])
        }
        return .ours(pairs)
    }

    nonisolated static let textModel = "mlx-community/Qwen3-4B-Instruct-2507-4bit"
    /// The host's default embedding model (OPENVOICE_EMBED_MODEL).
    nonisolated static let embedModel = "Qwen/Qwen3-Embedding-0.6B"
    /// The talk window's voice (OPENVOICE_TTS_MODEL).
    nonisolated static let voiceModel = "Qwen/Qwen3-TTS-12Hz-0.6B-CustomVoice"
    nonisolated private static let fastModel = modelDirectory.appending(path: "qwen3-asr-1.7b-q4")

    /// Whether a Hugging Face model is in the local cache, where
    /// start_local.sh's servers put it too.
    private static func isDownloaded(_ model: String) -> Bool { snapshot(model) != nil }

    /// Whether the local text model is on this Mac (StageEndpoints.environment).
    static var hasLocalTextModel: Bool { isDownloaded(textModel) }

    /// The model's files in the Hugging Face cache, if they are all there: the
    /// snapshot refs/main names, which is what its server, run offline, loads.
    private static func snapshot(_ model: String) -> URL? {
        let folder = FileManager.default.homeDirectoryForCurrentUser.appending(path: ".cache/huggingface/hub")
            .appending(path: "models--" + model.replacingOccurrences(of: "/", with: "--"))
        guard let commit = try? String(contentsOf: folder.appending(path: "refs/main"), encoding: .utf8)
            .trimmingCharacters(in: .whitespacesAndNewlines), !commit.isEmpty
        else { return nil }
        let snapshot = folder.appending(path: "snapshots/" + commit)
        return isComplete(snapshot) ? snapshot : nil
    }

    /// Whether a downloaded model has its config and every weights file. A
    /// download that stopped halfway has neither all of them nor, for a file
    /// still downloading, a link that resolves: its server would only fail.
    nonisolated static func isComplete(_ snapshot: URL) -> Bool {
        let exists = { (name: String) in FileManager.default.fileExists(atPath: snapshot.appending(path: name).path) }
        guard exists("config.json") else { return false }
        let index = snapshot.appending(path: "model.safetensors.index.json")
        guard let data = try? Data(contentsOf: index) else { return exists("model.safetensors") }
        guard let object = try? JSONSerialization.jsonObject(with: data) as? [String: Any],
              let files = (object["weight_map"] as? [String: String]).map({ Set($0.values) }), !files.isEmpty
        else { return false }
        return files.allSatisfy(exists)
    }

    /// The most of a log kept: each is trimmed to its end when its service
    /// starts, so vLLM's output doesn't fill the disk.
    nonisolated static let logLimit = 5 << 20

    /// Keeps the last `limit` bytes of the file at `url`, if it is longer.
    nonisolated static func trim(_ url: URL, to limit: Int) {
        guard let size = (try? FileManager.default.attributesOfItem(atPath: url.path)[.size]) as? Int, size > limit,
              let file = try? FileHandle(forReadingFrom: url)
        else { return }
        defer { try? file.close() }
        guard (try? file.seek(toOffset: UInt64(size - limit))) != nil, let tail = try? file.readToEnd() else { return }
        try? tail.write(to: url, options: .atomic)
    }

    private static func openLog(_ url: URL) -> FileHandle? {
        try? FileManager.default.createDirectory(at: logDirectory, withIntermediateDirectories: true)
        if !FileManager.default.fileExists(atPath: url.path) {
            FileManager.default.createFile(atPath: url.path, contents: nil)
        }
        trim(url, to: logLimit)
        let log = try? FileHandle(forWritingTo: url)
        _ = try? log?.seekToEnd()
        return log
    }

    /// Stops every process running this app's Python: what outlived an app
    /// that crashed or was killed. At launch, before anything starts; the
    /// model servers the last quit kept, and their engine processes, stay.
    private static func stopLeftovers(sparing kept: Set<pid_t>) {
        let ours = KeptModels.leftovers(ours: ourPythons(), kept: kept, parent: KeptModels.parent(of:))
        guard !ours.isEmpty else { return }
        ours.forEach { kill($0, SIGTERM) }
        usleep(1_000_000)
        ours.forEach { kill($0, SIGKILL) }
    }

    /// The processes running this app's Python or its Rust host: the host,
    /// the model servers and vLLM's engine processes, a download or an install.
    private static func ourPythons() -> [pid_t] {
        let prefix = bundledHost.map { $0.appending(path: "python").resolvingSymlinksInPath().path + "/" }
        let rust = bundledRustHost?.resolvingSymlinksInPath().path
        guard prefix != nil || rust != nil else { return [] }
        let me = getpid()
        var pids = [pid_t](repeating: 0, count: 8192)
        let count = Int(proc_listallpids(&pids, Int32(pids.count * MemoryLayout<pid_t>.size)))
        return pids.prefix(max(0, count)).filter { pid in
            guard pid > 0, pid != me else { return false }
            var path = [UInt8](repeating: 0, count: 4096)
            let length = proc_pidpath(pid, &path, UInt32(path.count))
            guard length > 0 else { return false }
            return isOurs(String(decoding: path.prefix(Int(length)), as: UTF8.self), python: prefix, rustHost: rust)
        }
    }

    /// The kept servers whose process still runs this app's Python. The file outlives a restart, and
    /// process IDs are reused: an ID that now belongs to another program is never ended or adopted.
    nonisolated static func stillOurs(_ kept: [Service: pid_t], ours: Set<pid_t>) -> [Service: pid_t] {
        kept.filter { ours.contains($0.value) }
    }

    nonisolated static func isPython(_ path: String, under prefix: String) -> Bool {
        path.hasPrefix(prefix)
    }

    /// A process of this app: on its Python, or exactly its Rust host. Never
    /// another copy of OpenVoice's, or a host someone started elsewhere.
    nonisolated static func isOurs(_ path: String, python prefix: String?, rustHost: String?) -> Bool {
        prefix.map { isPython(path, under: $0) } == true || path == rustHost
    }
}

/// Runs async work one piece at a time, in the order it was asked for.
@MainActor final class SerialTasks {
    private var last: Task<Void, Never>?
    private var waiting = 0
    /// Some work is running or waiting to.
    var busy: Bool { waiting > 0 }

    @discardableResult
    func run(_ work: @escaping @MainActor () async -> Void) -> Task<Void, Never> {
        waiting += 1
        let previous = last
        let task = Task { @MainActor in
            await previous?.value
            await work()
            waiting -= 1
        }
        last = task
        return task
    }
}
