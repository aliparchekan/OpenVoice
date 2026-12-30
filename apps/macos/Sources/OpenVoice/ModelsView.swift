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
    @State private var removalError: String?
    @State private var cloudEditors: Set<Stage> = []
    /// Models Ollama or LM Studio serve on this Mac, checked while the tab is open.
    @State private var localModels: [LocalServers.Model] = []

    /// One entry of a stage's dropdown.
    private enum Choice: Hashable {
        case speech(SpeechModel, fast: Bool)
        case builtIn
        case server(url: String, model: Data)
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
                if settings.computerUse.enabled {
                    // With the text model elsewhere, the local one runs only for this (and translation): its state and Download.
                    stageRow(.cua, service: StageEndpoints.waitsForTheLocalTextModel(.cua, endpoints.endpoints) ? .llm : nil) {
                        Text(tr("The text model, kept on this Mac", "文本模型，留在本机")).tag(Choice.builtIn)
                        localOptions(.cua)
                    }
                }
                if notesAndTools.notesActive {
                    HStack {
                        LabeledContent(tr("Notes", "笔记"), value: "Qwen3 Embedding 0.6B (1.2 GB)")
                        state(of: .embed)
                    }
                    progress(of: .embed)
                }
                if settings.agentTalk {
                    TalkModelRow()
                    if settings.talkModel == .builtIn {
                        HStack {
                            LabeledContent(tr("Talk window's voice", "对话窗口的声音"), value: "Qwen3 TTS 0.6B (2.5 GB)")
                            state(of: .voice)
                        }
                        progress(of: .voice)
                    }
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
                    if let removalError {
                        Text(removalError).font(.caption).foregroundStyle(.red)
                    } else if let freed {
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
                            if let error = endpoints.moveTranslationToTheTextModel() {
                                removalError = tr("The local model was kept because Translation couldn't be moved. \(error)",
                                                  "无法迁移翻译配置，已保留本地模型。\(error)")
                                return
                            }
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
                    let computerUse = model.service == .llm && settings.computerUse.enabled
                        && StageEndpoints.waitsForTheLocalTextModel(.cua, endpoints.endpoints)
                        ? tr(" Computer use in Agent also uses this model and stops without it.",
                             "Agent 的电脑操作也使用这个模型，删除后将停止工作。") : ""
                    Text(stops + tr("\(size) in \(model.folder.path) is deleted. You can download it again later. Other programs that use this model folder lose it too.",
                                    "\(model.folder.path) 中的 \(size) 会被删除。之后可以重新下载。使用这个模型文件夹的其他程序也将无法使用它。") + translation + computerUse)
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
    }

    /// A stage's dropdown: `options` first, then the server it is sent to (if
    /// any) and "Another server…"; with Download and the model's state beside
    /// it while it runs on this Mac.
    @ViewBuilder private func stageRow<Options: View>(_ stage: Stage, service: HostSupervisor.Service?,
                                                      @ViewBuilder options: () -> Options) -> some View {
        let saved = endpoints.endpoints[stage]
        let speechLocked = stage == .asr && (supervisor.sessionRunning || supervisor.states[.asr] == .downloading)
        HStack {
            Picker(stage.label, selection: choice(stage)) {
                options()
                if let saved {
                    let id = Data(saved.model.utf8)
                    if stage == .asr || !localModels.contains(where: { $0.url == saved.url && Data($0.id.utf8) == id }) {
                        Text(serverLabel(saved.url, saved.model)).tag(Choice.server(url: saved.url, model: id))
                    }
                }
                Divider()
                Text(tr("Another server…", "其他服务器…")).tag(Choice.another)
            }
            .pickerStyle(.menu)
            .disabled(speechLocked)
            if let service, saved == nil { state(of: service) }
            if saved != nil, !cloudEditors.contains(stage) {
                Button(tr("Edit", "编辑")) { _ = cloudEditors.insert(stage) }
                    .disabled(speechLocked)
            }
        }
        if let service, saved == nil { progress(of: service) }
        if cloudEditors.contains(stage) {
            StageEndpointEditor(stage: stage, saveDisabled: speechLocked) { _ = cloudEditors.remove(stage) }
        }
    }

    /// The models Ollama or LM Studio serve on this Mac, as choices.
    @ViewBuilder private func localOptions(_ stage: Stage) -> some View {
        ForEach(localModels, id: \.self) { model in
            Text(serverLabel(model.url, model.id)).tag(Choice.server(url: model.url, model: Data(model.id.utf8)))
        }
    }

    func serverLabel(_ url: String, _ model: String) -> String {
        let address = StageEndpoints.baseURL(url)?.absoluteString ?? StageEndpoints.check(url: url, hasKey: false)?.host
        return (LocalServers.name(of: url) ?? address ?? tr("Saved server", "已保存的服务器")) + " · " + model
    }

    private func choice(_ stage: Stage) -> Binding<Choice> {
        Binding(get: { current(stage) }, set: { choose($0, for: stage) })
    }

    private func current(_ stage: Stage) -> Choice {
        if let saved = endpoints.endpoints[stage] { return .server(url: saved.url, model: Data(saved.model.utf8)) }
        if stage == .asr { return .speech(settings.speechModel, fast: settings.speechModel == .qwen && settings.speechSpeed == .fast) }
        return .builtIn
    }

    private func choose(_ choice: Choice, for stage: Stage) {
        guard choice != current(stage) else { return }
        if choice != .another { cloudEditors.remove(stage) }
        switch choice {
        case .another:
            cloudEditors.insert(stage)
        case .builtIn:
            endpoints.clear(stage)
        case .speech(let model, let fast):
            if endpoints.endpoints[.asr] != nil { endpoints.clear(.asr) }
            settings.speechSpeed = fast ? .fast : .accurate
            settings.speechModel = model
        case .server(let url, let id):
            // Only servers on this Mac are offered here; one elsewhere goes through the editor's consent.
            _ = endpoints.set(stage, url: url, model: String(decoding: id, as: UTF8.self),
                              key: "", consent: false, exactModelID: id)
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
        removalError = nil
        Task {
            let bytes = await supervisor.remove(model)
            sizes[model.folder] = nil
            freed = bytes > 0 ? tr("Removed; \(gigabytes(bytes)) freed.", "已删除，释放了 \(gigabytes(bytes))。") : nil
        }
    }

    /// Download, its progress or Try Again, Loading or Ready, for the model `service` runs.
    @ViewBuilder private func state(of service: HostSupervisor.Service) -> some View {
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
        } else if !host.fastAvailable && supervisor.states[supervisor.server(of: .asrFast)] != .starting && !supervisor.switchingSpeed {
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
        return service.map { supervisor.states[supervisor.server(of: $0)] == .starting } ?? false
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
private struct StageEndpointEditor: View {
    let stage: Stage
    let saveDisabled: Bool
    let close: () -> Void
    private enum ConnectionField: Hashable { case url, key }
    @ObservedObject private var settings = AppSettings.shared
    @FocusState private var focus: ConnectionField?
    @State private var discovery = ModelDiscoveryState()
    // nil closes the catalog; an empty query browses the full list.
    @State private var query: String?
    @State private var exactModelID: Data?
    @State private var draft: EndpointDraft
    @State private var error: String?

    init(stage: Stage, saveDisabled: Bool, close: @escaping () -> Void) {
        self.stage = stage
        self.saveDisabled = saveDisabled
        self.close = close
        let saved = StageEndpoints.shared.endpoints[stage]
        _draft = State(initialValue: EndpointDraft(saved: saved, key: saved != nil ? Keychain.get(for: stage) ?? "" : ""))
        _exactModelID = State(initialValue: saved.map { Data($0.model.utf8) })
    }

    var body: some View {
        let url = draft.url, key = draft.key
        let base = StageEndpoints.baseURL(url, hasKey: !key.isEmpty)
        let request = discovery.request(connectionReady: base != nil && focus == nil)
        VStack(alignment: .leading, spacing: 12) {
            VStack(alignment: .leading, spacing: 12) {
                TextField(tr("API base URL", "API 基础 URL"), text: connectionField(\.url), prompt: Text("https://api.example.com"))
                    .focused($focus, equals: .url)
                SecureField(tr("API key (optional, HTTPS for remote servers)", "API 密钥（可选，远程服务器需用 HTTPS）"), text: connectionField(\.key))
                    .focused($focus, equals: .key)
                let path = stage == .asr ? "/v1/audio/transcriptions" : "/v1/chat/completions"
                Text(tr("Use an OpenAI-compatible base URL. A trailing /v1 is optional. The host sends POST requests to \(path) under this base.",
                        "请输入兼容 OpenAI 的基础 URL，末尾可带 /v1。Host 会向此基础 URL 下的 \(path) 发送 POST 请求。"))
                    .font(.caption)
                    .foregroundStyle(.secondary)
                if let base {
                    let catalog = "GET \(base.absoluteString)\(CloudModels.modelsPath)"
                    let speech = "\nGET \(base.absoluteString)\(CloudModels.speechModelsPath)"
                    Text(catalog + (stage == .asr ? speech : "") + "\nPOST \(base.absoluteString)\(path)")
                        .font(.caption).foregroundStyle(.secondary).textSelection(.enabled)
                }
                let modelInput = Binding(get: { query ?? draft.model }, set: { query = $0 })
                TextField(tr("Model ID", "模型 ID"), text: modelInput)
                Button(query == nil ? tr("Browse models", "浏览模型") : tr("Hide list", "收起列表")) {
                    query = query == nil ? "" : nil
                }
                Button(tr("Refresh", "刷新")) {
                    discovery = ModelDiscoveryState()
                    focus = nil
                }
                .disabled(base == nil)
                modelList(loading: request != nil)
                if let query, !query.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty {
                    Button(tr("Use \(query)", "使用 \(query)")) { select(query, exactID: nil) }
                }
                if stage == .asr {
                    Text(tr("Speech recognition merges the general and audio transcription model lists.",
                            "语音识别会合并通用模型列表和音频转写模型列表。"))
                        .font(.caption).foregroundStyle(.secondary)
                }
                Text(tr("Listing uses the draft server and key. It does not verify support for POST \(path).",
                        "模型列表使用草稿中的服务器和密钥获取，无法验证模型是否支持 POST \(path)。"))
                    .font(.caption).foregroundStyle(.secondary)
                if let base,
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
                    error = endpoints.set(stage, url: draft.url, model: draft.model, key: draft.key, consent: draft.consent,
                                          exactModelID: exactModelID)
                    if error == nil { dismiss() }
                }
                .disabled(ModelDiscoveryState.saveDisabled(stageLocked: saveDisabled, query: query))
            }
        }
        .onChange(of: draft.consent) { error = nil }
        .onChange(of: Data(draft.model.utf8)) { error = nil }
        .task(id: request) {
            guard let request, request == discovery.id, focus == nil, !Task.isCancelled else { return }
            do throws(CloudModels.Failure) {
                let catalog = try await CloudModels.discover(url: url, key: key, stage: stage)
                discovery.finish(.success(catalog), for: request)
            } catch {
                discovery.finish(.failure(error), for: request)
            }
        }
    }

    private func connectionField(_ field: WritableKeyPath<EndpointDraft, String>) -> Binding<String> {
        Binding(get: { draft[keyPath: field] }, set: { value in
            guard value != draft[keyPath: field] else { return }
            draft[keyPath: field] = value
            discovery = ModelDiscoveryState()
            query = nil
            error = nil
        })
    }

    private func select(_ model: String, exactID: Data?) {
        draft.model = model
        exactModelID = exactID
        query = nil
    }

    private func dismiss() {
        discovery = ModelDiscoveryState()
        close()
    }

    @ViewBuilder private func modelList(loading: Bool) -> some View {
        if case .success(let catalog)? = discovery.result, let warning = catalog.warning {
            Text(tr("Some model lists could not be loaded: \(message(for: warning))",
                    "部分模型列表未能加载：\(message(for: warning))"))
                .font(.caption).foregroundStyle(.orange)
        }
        switch discovery.result {
        case .success(let catalog)? where query != nil:
            let matches = ModelDiscoveryState.matching(catalog.ids, search: query ?? "")
            if matches.isEmpty {
                Text(tr("No matching models.", "没有匹配的模型。")).font(.caption)
            } else {
                ScrollView {
                    LazyVStack(alignment: .leading) {
                        ForEach(matches, id: \.self) { id in
                            let model = String(decoding: id, as: UTF8.self)
                            Button(Data(draft.model.utf8) == id ? "✓ " + model : model) {
                                select(model, exactID: id)
                            }
                            .buttonStyle(.borderless)
                        }
                    }
                }
                .frame(maxHeight: 120)
            }
        case .failure(let failure)?:
            Text(message(for: failure)).font(.caption)
        case .success?, nil:
            if loading { ProgressView(tr("Loading models…", "正在加载模型…")).controlSize(.small) }
        }
    }

    private func message(for failure: CloudModels.Failure) -> String {
        switch failure {
        case .invalidURL: tr("Enter a valid API base URL.", "请输入有效的 API 基础 URL。")
        case .invalidKey: tr("Check the API key format.", "请检查 API 密钥的格式。")
        case .authentication: tr("The server rejected the credentials.", "服务器拒绝了凭据。")
        case .unsupported: tr("This server does not support model listing.", "此服务器不支持列出模型。")
        case .network: tr("The server could not be reached or timed out.", "无法连接服务器，或请求超时。")
        case .emptyList: tr("The server listed no models.", "服务器未列出任何模型。")
        default: tr("Could not list models. Try Refresh or enter an ID.", "无法列出模型。请刷新或输入模型 ID。")
        }
    }
}

/// A request ID belongs to one connection edit or refresh, even if the same URL and key come back later.
struct ModelDiscoveryState {
    let id = UUID()
    private(set) var result: Result<CloudModels.Catalog, CloudModels.Failure>?

    func request(connectionReady: Bool) -> UUID? {
        connectionReady && result == nil ? id : nil
    }

    static func saveDisabled(stageLocked: Bool, query: String?) -> Bool {
        stageLocked || query != nil
    }

    mutating func finish(_ result: Result<CloudModels.Catalog, CloudModels.Failure>, for id: UUID) {
        guard self.id == id, !Task.isCancelled else { return }
        self.result = result
    }

    static func matching(_ ids: [String], search: String) -> [Data] {
        let query = search.trimmingCharacters(in: .whitespacesAndNewlines)
        return ids.filter { query.isEmpty || $0.localizedCaseInsensitiveContains(query) }.map { Data($0.utf8) }
    }
}

/// What holds the talks, and for a live model where its server is and whether it answers.
private struct TalkModelRow: View {
    @ObservedObject private var settings = AppSettings.shared
    @State private var address = AppSettings.shared.talkAddress
    /// Whether the server answers; nil until asked.
    @State private var answers: Bool?

    var body: some View {
        HStack {
            Picker(tr("Talk window", "对话窗口"), selection: $settings.talkModel) {
                ForEach(TalkModel.allCases) { Text($0.name).tag($0) }
            }
            .pickerStyle(.menu)
            if settings.talkModel != .builtIn, let answers {
                Label(answers ? tr("Answers", "有响应") : tr("Not running", "未运行"),
                      systemImage: answers ? "checkmark.circle.fill" : "exclamationmark.circle")
                    .font(.caption)
                    .foregroundStyle(answers ? .green : .orange)
            }
        }
        .onChange(of: settings.talkAddress) { address = settings.talkAddress }
        if settings.talkModel != .builtIn {
            TextField(tr("Its server's address", "服务器地址"), text: $address)
                .onSubmit { if let checked = settings.talkModel.checked(address) { settings.talkAddress = checked } }
            if settings.talkModel.checked(address) == nil {
                Text(tr("Use an address on this Mac like \(settings.talkModel.address).", "请使用本机地址，例如 \(settings.talkModel.address)。"))
                    .font(.caption)
                    .foregroundStyle(.orange)
            } else if address != settings.talkAddress {
                Text(tr("Press Return to use this address.", "按回车键使用此地址。")).font(.caption).foregroundStyle(.secondary)
            }
            Text(tr("This one model hears and speaks by itself. OpenVoice doesn't install it: start \(settings.talkModel.server) on this Mac first. It only talks, so there are no tools, notes or web lookups in a talk.",
                    "该模型自己听、自己说。OpenVoice 不会安装它：请先在本机启动 \(settings.talkModel.server)。它只会对话，因此对话中没有工具、笔记或网页查询。"))
                .font(.caption)
                .foregroundStyle(.secondary)
                .task(id: settings.talkAddress) {
                    answers = nil
                    while !Task.isCancelled {
                        answers = await TalkModel.answers(settings.talkAddress)
                        try? await Task.sleep(for: .seconds(3))
                    }
                }
        }
    }
}
