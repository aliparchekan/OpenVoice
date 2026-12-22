import SwiftUI

/// The Model tab: one choice per stage (a built-in model, one another app
/// serves on this Mac, or another server: StageEndpoints), with Download and
/// its state beside it; the models on this Mac, to remove; and whether each
/// of the host's models answers.
struct ModelsView: View {
    @ObservedObject private var settings = AppSettings.shared
    @ObservedObject private var host = HostStatus.shared
    @ObservedObject private var supervisor = HostSupervisor.shared
    @ObservedObject private var notesAndTools = NotesAndTools.shared
    @ObservedObject private var endpoints = StageEndpoints.shared
    /// The model the user asked to remove, while they confirm.
    @State private var removing: HostSupervisor.DownloadedModel?
    /// Each downloaded model's size, measured off the main thread.
    @State private var sizes: [URL: Int64] = [:]
    @State private var freed: String?
    @State private var editing: Stage?
    /// Models Ollama or LM Studio serve on this Mac, checked while the tab is open.
    @State private var localModels: [LocalServers.Model] = []

    /// One entry of a stage's dropdown.
    private enum Choice: Hashable {
        case speech(SpeechModel, fast: Bool)
        case builtIn
        case server(url: String, model: String)
        /// Opens the sheet to name a server.
        case another
    }

    var body: some View {
        // A model still downloading is listed once it is done, so its size is measured whole.
        let downloaded = HostSupervisor.downloadedModels().filter { $0.service.map { supervisor.states[$0] != .downloading } ?? true }
        Form {
            Section(tr("Models", "模型")) {
                stageRow(.asr, service: settings.speechModel == .qwen && settings.speechSpeed == .fast ? .asrFast : .asr) {
                    ForEach(SpeechModel.allCases) { model in
                        Text(model == .qwen ? model.name + tr(" · Accurate (\(model.download))", " · 精确（\(model.download)）")
                                            : model.name + " (\(model.download))")
                            .tag(Choice.speech(model, fast: false))
                        if model == .qwen {
                            Text(model.name + (settings.speechRuntime == .mlx
                                               ? tr(" · Fast (4-bit, nothing more to download)", " · 快速（4 位，无需另外下载）")
                                               : tr(" · Fast (+2.1 GB, built on this Mac)", " · 快速（另需 2.1 GB，在本机构建）")))
                                .tag(Choice.speech(.qwen, fast: true))
                        }
                    }
                }
                if endpoints.endpoints[.asr] == nil && settings.speechModel == .qwen && settings.speechSpeed == .fast {
                    fastModel
                }
                if endpoints.endpoints[.asr] == nil && settings.speechModel == .qwen {
                    Picker(tr("Run speech models with", "语音模型运行方式"), selection: $settings.speechRuntime) {
                        ForEach(SpeechRuntime.allCases) { Text($0.name).tag($0) }
                    }
                    // Switching restarts the speech servers, which would cancel a download or an install.
                    .disabled(supervisor.sessionRunning || supervisor.states[.asr] == .downloading
                              || supervisor.states[.asrFast] == .installing)
                    Text(tr("MLX is ready a few seconds after launch and answers a little faster. vLLM takes about half a minute to start.",
                            "MLX 启动后几秒即可使用，响应也略快；vLLM 启动约需半分钟。"))
                        .font(.caption)
                        .foregroundStyle(.secondary)
                }
                stageRow(.llm, service: .llm) {
                    Text(tr("Qwen3 4B Instruct (built in, 2.3 GB)", "Qwen3 4B Instruct（内置，2.3 GB）")).tag(Choice.builtIn)
                    localOptions(.llm)
                }
                stageRow(.mt, service: nil) {
                    Text(tr("Qwen3 4B Instruct (built in)", "Qwen3 4B Instruct（内置）")).tag(Choice.builtIn)
                    localOptions(.mt)
                }
                if notesAndTools.notesActive {
                    HStack {
                        LabeledContent(tr("Notes", "笔记"), value: "Qwen3 Embedding 0.6B (1.2 GB)")
                        state(of: .embed)
                    }
                    progress(of: .embed)
                }
                notes
            }

            if HostSupervisor.bundledRuntime != nil {
                Section(tr("Downloaded on this Mac", "本机已下载")) {
                    ForEach(downloaded) { model in
                        HStack {
                            Text(model.name)
                            Spacer()
                            Text(sizes[model.folder].map(gigabytes) ?? "…")
                                .font(.caption)
                                .foregroundStyle(.secondary)
                                .monospacedDigit()
                            Button(tr("Remove…", "删除…")) { removing = model }
                                .disabled(!supervisor.canRemove(model))
                        }
                    }
                    Text(downloaded.isEmpty
                         ? tr("Nothing downloaded yet. Choose a model above and click Download.", "尚未下载任何模型。请在上方选择模型并点击「下载」。")
                         : tr("Downloaded once from Hugging Face, then everything runs on this Mac.", "从 Hugging Face 下载一次，之后全部在本机运行。"))
                        .font(.caption)
                        .foregroundStyle(.secondary)
                    if let freed {
                        Text(freed).font(.caption).foregroundStyle(.secondary)
                    }
                }
                .task(id: downloaded.map(\.folder)) {
                    for model in downloaded where sizes[model.folder] == nil {
                        let folder = model.folder
                        sizes[folder] = await Task.detached { HostSupervisor.size(of: folder) }.value
                    }
                }
                .confirmationDialog(removing.map { tr("Remove \($0.name)?", "删除 \($0.name)？") } ?? "",
                                    isPresented: Binding(get: { removing != nil }, set: { if !$0 { removing = nil } }),
                                    presenting: removing) { model in
                    if let server = translationServer(removing: model) {
                        Button(tr("Remove, and Translate on \(server)", "删除，并在 \(server) 上翻译"), role: .destructive) {
                            endpoints.moveTranslationToTheTextModel()
                            remove(model)
                        }
                    }
                    Button(tr("Remove", "删除"), role: .destructive) { remove(model) }
                } message: { model in
                    let size = sizes[model.folder].map(gigabytes) ?? tr("calculating…", "计算中…")
                    let stops = model.service != nil ? tr("Its server stops, and ", "它的服务器会停止，") : ""
                    let translation = translationServer(removing: model).map { server in
                        tr(" Translation still uses this model. To keep translating, send it to \(server) too: it gets \(Stage.mt.sends).",
                           "翻译仍在使用这个模型。要继续翻译，也把翻译发送到 \(server)：它会收到\(Stage.mt.sends)。")
                    } ?? ""
                    Text(stops + tr("\(size) in \(model.folder.path) is deleted. You can download it again later. Other programs that use this model folder lose it too.",
                                    "\(model.folder.path) 中的 \(size) 会被删除。之后可以重新下载。使用这个模型文件夹的其他程序也将无法使用它。") + translation)
                }
            }

            Section(tr("Backend status", "后端状态")) {
                if let health = host.health {
                    ForEach(health.backends.sorted(by: { $0.key < $1.key }), id: \.key) { key, backend in
                        HStack {
                            if !backend.ok && isLoading(key) {
                                ProgressView().controlSize(.small)
                            } else {
                                Image(systemName: backend.ok ? "checkmark.circle.fill" : "xmark.circle.fill")
                                    .foregroundStyle(backend.ok ? .green : .red)
                            }
                            Text(label(for: key) + (!backend.ok && isLoading(key) ? tr(" — loading…", " — 加载中…") : ""))
                            Spacer()
                            Text((backend.model ?? "—") + (backend.local == false ? " · " + (backend.host ?? "") : ""))
                                .font(.caption)
                                .foregroundStyle(.secondary)
                        }
                    }
                } else if let error = host.error {
                    Text(tr("Couldn't reach the host: ", "无法连接 Host：") + error)
                        .font(.caption)
                        .foregroundStyle(.secondary)
                } else {
                    Text(tr("Checking…", "检查中…"))
                        .font(.caption)
                        .foregroundStyle(.secondary)
                }
                Button(tr("Refresh", "刷新")) { Task { await host.refresh() } }
            }
        }
        .formStyle(.grouped)
        .frame(minWidth: 480, minHeight: 360)
        .task { await host.refresh() }
        .task {
            // Ollama or LM Studio may start while the tab is open.
            while !Task.isCancelled {
                let found = await LocalServers.models()
                if found != localModels { localModels = found }
                try? await Task.sleep(for: .seconds(5))
            }
        }
        .sheet(item: $editing) { EndpointSheet(stage: $0) }
    }

    /// A stage's dropdown: `options` first, then the server it is sent to (if
    /// any) and "Another server…"; with Download and the model's state beside
    /// it while it runs on this Mac.
    @ViewBuilder private func stageRow<Options: View>(_ stage: Stage, service: HostSupervisor.Service?,
                                                      @ViewBuilder options: () -> Options) -> some View {
        let saved = endpoints.endpoints[stage]
        HStack {
            Picker(stage.label, selection: choice(stage)) {
                options()
                if let saved, !localModels.contains(.init(url: saved.url, id: saved.model)) {
                    Text(serverLabel(saved.url, saved.model)).tag(Choice.server(url: saved.url, model: saved.model))
                }
                Divider()
                Text(tr("Another server…", "其他服务器…")).tag(Choice.another)
            }
            .pickerStyle(.menu)
            .disabled(stage == .asr && (supervisor.sessionRunning || supervisor.states[.asr] == .downloading))
            if let service, saved == nil { state(of: service) }
        }
        if let service, saved == nil { progress(of: service) }
    }

    /// The models Ollama or LM Studio serve on this Mac, as choices.
    @ViewBuilder private func localOptions(_ stage: Stage) -> some View {
        ForEach(localModels, id: \.self) { model in
            Text(serverLabel(model.url, model.id)).tag(Choice.server(url: model.url, model: model.id))
        }
    }

    private func serverLabel(_ url: String, _ model: String) -> String {
        (LocalServers.name(of: url) ?? URLComponents(string: url)?.host ?? url) + " · " + model
    }

    private func choice(_ stage: Stage) -> Binding<Choice> {
        Binding(get: { current(stage) }, set: { choose($0, for: stage) })
    }

    private func current(_ stage: Stage) -> Choice {
        if let saved = endpoints.endpoints[stage] { return .server(url: saved.url, model: saved.model) }
        if stage == .asr { return .speech(settings.speechModel, fast: settings.speechModel == .qwen && settings.speechSpeed == .fast) }
        return .builtIn
    }

    private func choose(_ choice: Choice, for stage: Stage) {
        guard choice != current(stage) else { return }
        switch choice {
        case .another:
            editing = stage
        case .builtIn:
            endpoints.clear(stage)
        case .speech(let model, let fast):
            if endpoints.endpoints[.asr] != nil { endpoints.clear(.asr) }
            settings.speechSpeed = fast ? .fast : .accurate
            settings.speechModel = model
        case .server(let url, let model):
            // Only servers on this Mac are offered here; one elsewhere goes through the sheet's consent.
            _ = endpoints.set(stage, url: url, model: model, key: "", consent: false)
        }
    }

    /// What the choices above mean, and what is waiting.
    @ViewBuilder private var notes: some View {
        Text(tr("Each stage runs on this Mac unless you choose another server: your own, or a paid cloud model (any OpenAI-compatible server). Only that stage's input leaves this Mac. The Cohere speech models are smaller and faster but make more mistakes in Chinese; the README compares them.",
                "除非你选择其他服务器（你自己的，或付费云端模型：任何兼容 OpenAI 的服务器），每个阶段都在本机运行。只有该阶段的输入会离开本机。Cohere 语音模型更小、更快，但中文错误更多；README 中有对比。"))
            .font(.caption)
            .foregroundStyle(.secondary)
        if supervisor.sessionRunning {
            Text(tr("Stop dictating to switch the speech model.", "停止听写后才能切换语音模型。"))
                .font(.caption)
                .foregroundStyle(.orange)
        }
        if StageEndpoints.translationWaitsForTheLocalTextModel(endpoints.endpoints),
           supervisor.states[.llm] == .notDownloaded {
            Text(tr("Translation runs on this Mac's text model, which isn't downloaded. Choose the built-in text model and download it, or choose another server for translation.",
                    "翻译使用本机的文本模型，但它尚未下载。请选择内置文本模型并下载，或为翻译选择其他服务器。"))
                .font(.caption)
                .foregroundStyle(.orange)
        }
        if supervisor.state == .external {
            Text(tr("The host on port \(HostSupervisor.Service.host.port) wasn't started by this app, so it keeps the settings it was started with.",
                    "\(HostSupervisor.Service.host.port) 端口上的 Host 不是本应用启动的，所以它保留自己启动时的设置。"))
                .font(.caption)
                .foregroundStyle(.orange)
        }
    }

    /// The text model's server off this Mac, when removing the local text
    /// model would leave translation, kept on this Mac, without a model.
    private func translationServer(removing model: HostSupervisor.DownloadedModel) -> String? {
        guard model.service == .llm, StageEndpoints.translationWaitsForTheLocalTextModel(endpoints.endpoints),
              let url = endpoints.endpoints[.llm]?.url else { return nil }
        return StageEndpoints.baseURL(url)?.host
    }

    private func remove(_ model: HostSupervisor.DownloadedModel) {
        Task {
            let bytes = await supervisor.remove(model)
            sizes[model.folder] = nil
            freed = bytes > 0 ? tr("Removed; \(gigabytes(bytes)) freed.", "已删除，释放了 \(gigabytes(bytes))。") : nil
        }
    }

    /// Download, its progress or Try Again, Loading or Ready, for the model `service` runs.
    @ViewBuilder private func state(of service: HostSupervisor.Service) -> some View {
        switch supervisor.states[service] {
        case .downloading:
            Button(tr("Cancel", "取消")) { supervisor.cancelDownload(service) }
        case .failed where supervisor.canDownload(service):
            Button(tr("Try Again", "重试")) { supervisor.download(service) }
        case _ where supervisor.canDownload(service):
            Button(tr("Download", "下载")) { supervisor.download(service) }
        case .off where service == .llm && supervisor.textDeferred:
            Text(tr("Loads when needed", "按需加载")).font(.caption).foregroundStyle(.secondary)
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

    @ViewBuilder private func progress(of service: HostSupervisor.Service) -> some View {
        if supervisor.states[service] == .downloading {
            let transfer = supervisor.downloads[service] ?? .init()
            if transfer.total > 0 {
                ProgressView(value: Double(transfer.done), total: Double(transfer.total))
                Text(gigabytes(transfer.done) + " / " + gigabytes(transfer.total))
                    .font(.caption)
                    .foregroundStyle(.secondary)
                    .monospacedDigit()
            } else {
                ProgressView().progressViewStyle(.linear)
                Text(tr("Starting the download…", "正在开始下载…")).font(.caption).foregroundStyle(.secondary)
            }
        } else if case .failed(let why) = supervisor.states[service] {
            Text(why).font(.caption).foregroundStyle(.red)
        }
    }

    private func gigabytes(_ bytes: Int64) -> String {
        String(format: "%.1f GB", Double(bytes) / 1e9)
    }

    /// The fast speech model, when chosen: Download for the speech model it is
    /// built from, Install, or why it isn't answering yet.
    @ViewBuilder private var fastModel: some View {
        if supervisor.states[.asr] == .notDownloaded || supervisor.states[.asr] == .downloading {
            HStack {
                Text(tr("The fast model is built from Qwen3-ASR 1.7B: download that first.", "快速模型由 Qwen3-ASR 1.7B 构建：请先下载它。"))
                    .font(.caption)
                    .foregroundStyle(.secondary)
                Spacer()
                state(of: .asr)
            }
            progress(of: .asr)
        } else if supervisor.states[.asrFast] == .installing {
            HStack {
                ProgressView().controlSize(.small)
                Text(tr("Installing the fast speech model, about a minute…", "正在安装快速语音模型，约需一分钟…"))
                    .font(.caption)
            }
        } else if supervisor.canInstallFastModel {
            HStack {
                Text(tr("The fast model is built on this Mac from the speech model, without downloading anything, and takes 2.1 GB.",
                        "快速模型由语音模型在本机构建，不用下载，占用 2.1 GB。"))
                    .font(.caption)
                    .foregroundStyle(.secondary)
                Spacer()
                Button(tr("Install", "安装")) { supervisor.installFastModel() }
            }
        } else if !host.fastAvailable && supervisor.states[.asrFast] != .starting && !supervisor.switchingSpeed {
            // With Fast chosen, the fast model is the only speech server (HostSupervisor.fastOnly).
            Text(HostSupervisor.fastOnly()
                 ? tr("The fast speech model isn't answering, so dictation can't run. Choose Accurate, or quit and reopen OpenVoice.",
                      "快速语音模型没有响应，暂时无法听写。请改选精确模式，或退出后重新打开 OpenVoice。")
                 : tr("The fast speech model isn't answering, so Accurate is used for now.", "快速语音模型没有响应，所以暂时使用精确模式。"))
                .font(.caption)
                .foregroundStyle(.secondary)
        }
    }

    /// Whether the app is still loading the model behind a /v1/health
    /// backend: loaded again at every launch, so not answering yet.
    private func isLoading(_ key: String) -> Bool {
        let service: HostSupervisor.Service? = switch key {
        case "asr": .asr
        case "asr_fast": .asrFast
        case "llm": .llm
        case "embed": .embed
        default: nil
        }
        return service.map { supervisor.states[$0] == .starting } ?? false
    }

    private func label(for key: String) -> String {
        switch key {
        case "asr": return tr("Speech recognition (ASR)", "语音识别（ASR）")
        case "asr_fast": return tr("Speech recognition (fast)", "语音识别（快速）")
        case "llm": return tr("Language model (LLM)", "语言模型（LLM）")
        case "mt": return tr("Translation model (MT)", "翻译模型（MT）")
        case "embed": return tr("Notes model (embeddings)", "笔记模型（向量）")
        default: return key
        }
    }
}

/// Where one stage runs: this Mac, or a server the user names, with its
/// model, an API key if it needs one, and the user's consent to send there.
private struct EndpointSheet: View {
    let stage: Stage
    @Environment(\.dismiss) private var dismiss
    @State private var elsewhere: Bool
    @State private var draft: EndpointDraft
    @State private var error: String?

    init(stage: Stage) {
        self.stage = stage
        let saved = StageEndpoints.shared.endpoints[stage]
        _elsewhere = State(initialValue: saved != nil)
        _draft = State(initialValue: EndpointDraft(saved: saved, key: saved != nil ? Keychain.get(for: stage) ?? "" : ""))
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 12) {
            Text(stage.label).font(.headline)
            Picker(tr("Runs on", "运行于"), selection: $elsewhere) {
                Text(tr("This Mac", "本机")).tag(false)
                Text(tr("Another server", "其他服务器")).tag(true)
            }
            .pickerStyle(.radioGroup)
            if elsewhere {
                Form {
                    TextField(tr("API Base URL", "API 基础 URL"), text: $draft.url, prompt: Text("https://api.example.com"))
                    TextField(tr("Model", "模型"), text: $draft.model)
                    SecureField(tr("API key (if it needs one)", "API 密钥（如需要）"), text: $draft.key)
                }
                let path = stage == .asr ? "/v1/audio/transcriptions" : "/v1/chat/completions"
                Text(tr("Use an OpenAI-compatible base URL. A trailing /v1 is optional. The host sends POST requests to \(path) under this base.",
                        "请输入兼容 OpenAI 的基础 URL，末尾可带 /v1。Host 会向此基础 URL 下的 \(path) 发送 POST 请求。"))
                    .font(.caption)
                    .foregroundStyle(.secondary)
                if let base = StageEndpoints.baseURL(draft.url, hasKey: !draft.key.isEmpty),
                   let server = StageEndpoints.check(url: base.absoluteString, hasKey: !draft.key.isEmpty), !server.local {
                    Toggle(isOn: $draft.consent) {
                        Text(tr("Send \(stage.sends) to \(server.host). It leaves this Mac, and that server's own terms apply.",
                                "把\(stage.sends)发送到 \(server.host)。这些内容会离开本机，并适用该服务器自己的条款。"))
                    }
                    .toggleStyle(.checkbox)
                }
            }
            if let error {
                Text(error).font(.caption).foregroundStyle(.red)
            }
            Text(tr("The host restarts to use it.", "Host 会重启以使用新设置。"))
                .font(.caption)
                .foregroundStyle(.secondary)
            HStack {
                Spacer()
                Button(tr("Cancel", "取消"), role: .cancel) { dismiss() }
                Button(tr("Save", "保存")) {
                    let endpoints = StageEndpoints.shared
                    if !elsewhere {
                        if endpoints.endpoints[stage] != nil { endpoints.clear(stage) }
                        dismiss()
                        return
                    }
                    error = endpoints.set(stage, url: draft.url, model: draft.model, key: draft.key, consent: draft.consent)
                    if error == nil { dismiss() }
                }
                .keyboardShortcut(.defaultAction)
            }
        }
        .padding(20)
        .frame(width: 460)
    }
}
