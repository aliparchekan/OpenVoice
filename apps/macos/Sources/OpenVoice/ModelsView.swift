import SwiftUI

/// The Model tab: the models on this Mac (download, remove), where each
/// stage runs (this Mac, or a server the user sets: StageEndpoints), and the
/// one model choice that is a per-request toggle, `options.speed`.
struct ModelsView: View {
    @ObservedObject private var settings = AppSettings.shared
    @ObservedObject private var host = HostStatus.shared
    @ObservedObject private var supervisor = HostSupervisor.shared
    @ObservedObject private var notesAndTools = NotesAndTools.shared
    @ObservedObject private var endpoints = StageEndpoints.shared
    /// The model the user asked to remove, while they confirm.
    @State private var removing: HostSupervisor.Service?
    @State private var freed: String?
    @State private var editing: Stage?

    var body: some View {
        Form {
            if HostSupervisor.bundledRuntime != nil {
                speechModels
                Section(tr("Models on this Mac", "本机模型")) {
                    modelRow(.asr, name: tr("ASR model", "ASR 模型"),
                             detail: settings.speechModel.name + " · " + settings.speechModel.download)
                    modelRow(.llm, name: tr("LLM model", "LLM 模型"), detail: "Qwen3 4B Instruct, 4-bit · 2.3 GB")
                    if notesAndTools.notesActive {
                        modelRow(.embed, name: tr("Notes model", "笔记模型"), detail: "Qwen3 Embedding 0.6B · 1.2 GB")
                    }
                    Text(tr("Downloaded once from Hugging Face, then everything runs on this Mac. The ASR model is needed to dictate; the LLM model cleans up, translates and answers.",
                            "从 Hugging Face 下载一次，之后全部在本机运行。听写需要 ASR 模型；整理、翻译和回答需要 LLM 模型。"))
                        .font(.caption)
                        .foregroundStyle(.secondary)
                    if let freed {
                        Text(freed).font(.caption).foregroundStyle(.secondary)
                    }
                }
                .confirmationDialog(removing.map { tr("Remove the \($0.label.lowercased())?", "删除\($0.label)？") } ?? "",
                                    isPresented: Binding(get: { removing != nil }, set: { if !$0 { removing = nil } }),
                                    presenting: removing) { service in
                    Button(tr("Remove", "删除"), role: .destructive) {
                        Task {
                            let bytes = await supervisor.remove(service)
                            freed = bytes > 0 ? tr("Removed; \(gigabytes(bytes)) freed.", "已删除，释放了 \(gigabytes(bytes))。") : nil
                        }
                    }
                } message: { service in
                    let folder = HostSupervisor.modelFolder(service)
                    Text(tr("Its server stops, and \(folder.map { gigabytes(HostSupervisor.size(of: $0)) } ?? "") in \(folder?.path ?? "") is deleted. You can download it again later. Other programs that use this model folder lose it too.",
                            "它的服务器会停止，\(folder?.path ?? "") 中的 \(folder.map { gigabytes(HostSupervisor.size(of: $0)) } ?? "") 会被删除。之后可以重新下载。使用这个模型文件夹的其他程序也将无法使用它。"))
                }
            }

            Section(tr("Speed", "速度")) {
                Picker(tr("Speech recognition speed", "语音识别速度"), selection: $settings.speechSpeed) {
                    Text(tr("Accurate", "精确")).tag(SpeechSpeed.accurate)
                    Text(tr("Fast", "快速")).tag(SpeechSpeed.fast)
                }
                .pickerStyle(.radioGroup)
                .disabled(!host.fastAvailable)

                Text(host.fastAvailable
                     ? tr("Fast uses the host's smaller speech model for lower latency; Accurate uses the full model.",
                          "快速使用 host 的较小语音模型以降低延迟；精确使用完整模型。")
                     : isLoading("asr_fast")
                     ? tr("The fast speech model is loading into memory, as at every launch; Fast can be chosen in a moment.",
                          "快速语音模型正在加载到内存（每次启动都会加载），稍后即可选择「快速」。")
                     : settings.speechModel.isCohere && !StageEndpoints.shared.endpoints.keys.contains(.asr)
                     ? tr("\(settings.speechModel.name) is already fast, so there is no separate fast model.",
                          "\(settings.speechModel.name) 本身就很快，所以没有单独的快速模型。")
                     : host.fastConfigured
                     ? tr("The host's fast speech model isn't answering, so Accurate is used.",
                          "host 的快速语音模型没有响应，所以使用精确模式。")
                     : tr("This host wasn't started with a fast speech model (OPENVOICE_ASR_FAST_URL), so only Accurate is available.",
                          "这个 Host 启动时没有配置快速语音模型（OPENVOICE_ASR_FAST_URL），所以目前只能用精确模式。"))
                    .font(.caption)
                    .foregroundStyle(.secondary)
                fastModel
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

            Section(tr("Where each stage runs", "各阶段在哪里运行")) {
                ForEach(Stage.allCases) { stage in
                    HStack {
                        Text(stage.label)
                        Spacer()
                        Text(endpoints.endpoints[stage].map { URLComponents(string: $0.url)?.host ?? $0.url } ?? tr("This Mac", "本机"))
                            .font(.caption)
                            .foregroundStyle(.secondary)
                        Button(tr("Change…", "更改…")) { editing = stage }
                    }
                }
                Text(tr("Every stage runs on this Mac unless you send it to another server: your own, or a paid cloud model (any OpenAI-compatible server). Only that stage's input leaves this Mac.",
                        "除非你把某个阶段发送到其他服务器（你自己的，或付费云端模型：任何兼容 OpenAI 的服务器），所有阶段都在本机运行。只有该阶段的输入会离开本机。"))
                    .font(.caption)
                    .foregroundStyle(.secondary)
                if supervisor.state == .external {
                    Text(tr("The host on port \(HostSupervisor.Service.host.port) wasn't started by this app, so it keeps the settings it was started with.",
                            "\(HostSupervisor.Service.host.port) 端口上的 Host 不是本应用启动的，所以它保留自己启动时的设置。"))
                        .font(.caption)
                        .foregroundStyle(.orange)
                }
            }
        }
        .formStyle(.grouped)
        .frame(minWidth: 480, minHeight: 360)
        .task { await host.refresh() }
        .sheet(item: $editing) { EndpointSheet(stage: $0) }
    }

    /// The speech models to choose from, with how each did in the same test
    /// (asr-pipeline.md): a smaller download and faster, or fewer mistakes in Chinese.
    private var speechModels: some View {
        Section(tr("Speech model", "语音模型")) {
            Picker(tr("Speech model", "语音模型"), selection: $settings.speechModel) {
                ForEach(SpeechModel.allCases) { model in
                    Text(model.name + (model == .qwen ? tr(" (default)", "（默认）") : "")).tag(model)
                }
            }
            .pickerStyle(.radioGroup)
            .labelsHidden()
            .disabled(supervisor.sessionRunning || supervisor.states[.asr] == .downloading)
            Grid(alignment: .leading, horizontalSpacing: 14, verticalSpacing: 4) {
                GridRow {
                    Text(tr("Model", "模型"))
                    Text(tr("Download", "下载"))
                    Text(tr("Chinese errors", "中文错字率"))
                    Text(tr("English errors", "英文错词率"))
                    Text(tr("Time per sentence", "每句耗时"))
                }
                .foregroundStyle(.secondary)
                ForEach(SpeechModel.allCases) { model in
                    GridRow {
                        Text(model.name).fontWeight(model == settings.speechModel ? .semibold : .regular)
                        Text(model.download)
                        Text(model.chineseErrors)
                        Text(model.englishErrors)
                        Text(model.timePerClip)
                    }
                    .monospacedDigit()
                }
            }
            .font(.caption)
            Text(tr("Measured on an M1 Max with 72 short sentences read by synthetic voices. The Cohere models are smaller to download and faster, but make more mistakes in Chinese on unclear speech, and they don't use your vocabulary words. With a Cohere model there is no separate fast model. Switching models restarts speech recognition; a model you haven't downloaded waits for Download below.",
                    "在 M1 Max 上用 72 句合成语音短句测得。Cohere 模型下载更小、更快，但在不清晰的中文语音上错误更多，而且不使用你的词汇表。选用 Cohere 模型时没有单独的快速模型。切换模型会重启语音识别；尚未下载的模型需要在下方点击「下载」。"))
                .font(.caption)
                .foregroundStyle(.secondary)
            if supervisor.sessionRunning {
                Text(tr("Stop dictating to switch models.", "停止听写后才能切换模型。"))
                    .font(.caption)
                    .foregroundStyle(.orange)
            }
        }
    }

    /// A model the user downloads: its state, and Download, its progress or Try Again.
    @ViewBuilder private func modelRow(_ service: HostSupervisor.Service, name: String, detail: String) -> some View {
        VStack(alignment: .leading, spacing: 6) {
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
                if supervisor.canRemove(service) {
                    Button(tr("Remove…", "删除…")) { removing = service }
                }
            }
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
    }

    private func gigabytes(_ bytes: Int64) -> String {
        String(format: "%.1f GB", Double(bytes) / 1e9)
    }

    /// Installing the fast speech model, when this Mac doesn't have it yet.
    @ViewBuilder private var fastModel: some View {
        if supervisor.states[.asrFast] == .installing {
            HStack {
                ProgressView().controlSize(.small)
                Text(tr("Installing the fast speech model, about a minute…",
                        "正在安装快速语音模型，约需一分钟…"))
                    .font(.caption)
            }
        } else if supervisor.canInstallFastModel {
            HStack {
                Text(tr("The fast speech model isn't installed. It is built on this Mac from the speech model, without downloading anything, and takes 2.1 GB.",
                        "快速语音模型尚未安装。它由语音模型在本机构建，不用下载，占用 2.1 GB。"))
                    .font(.caption)
                    .foregroundStyle(.secondary)
                Spacer()
                Button(tr("Install Fast Model", "安装快速模型")) { supervisor.installFastModel() }
            }
        } else if case .failed(let why) = supervisor.states[.asrFast] {
            Text(tr("Fast speech model: ", "快速语音模型：") + why)
                .font(.caption)
                .foregroundStyle(.red)
        }
        if supervisor.canRemove(.asrFast) {
            HStack {
                Text(tr("The fast speech model is installed on this Mac.", "快速语音模型已安装在本机。"))
                    .font(.caption)
                    .foregroundStyle(.secondary)
                Spacer()
                Button(tr("Remove…", "删除…")) { removing = .asrFast }
            }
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
    @State private var url: String
    @State private var model: String
    @State private var key: String
    /// The server's host name the user agreed to send to; another server asks again.
    @State private var agreed: String?
    @State private var error: String?

    init(stage: Stage) {
        self.stage = stage
        let saved = StageEndpoints.shared.endpoints[stage]
        _elsewhere = State(initialValue: saved != nil)
        _url = State(initialValue: saved?.url ?? "")
        _model = State(initialValue: saved?.model ?? "")
        _key = State(initialValue: saved != nil ? Keychain.get(for: stage) ?? "" : "")
        _agreed = State(initialValue: saved?.consentedHost)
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
                    TextField(tr("Server", "服务器"), text: $url, prompt: Text("https://api.example.com"))
                    TextField(tr("Model", "模型"), text: $model)
                    SecureField(tr("API key (if it needs one)", "API 密钥（如需要）"), text: $key)
                }
                Text(tr("Any OpenAI-compatible server: one you run, or a paid cloud model. The key stays in your keychain.",
                        "任何兼容 OpenAI 的服务器：你自己运行的，或付费云端模型。密钥保存在你的钥匙串中。"))
                    .font(.caption)
                    .foregroundStyle(.secondary)
                if let server = StageEndpoints.check(url: url, hasKey: !key.isEmpty), !server.local {
                    Toggle(isOn: Binding(get: { agreed == server.host }, set: { agreed = $0 ? server.host : nil })) {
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
                    let host = StageEndpoints.check(url: url, hasKey: !key.isEmpty)?.host
                    error = endpoints.set(stage, url: url, model: model, key: key, consent: host != nil && agreed == host)
                    if error == nil { dismiss() }
                }
                .keyboardShortcut(.defaultAction)
            }
        }
        .padding(20)
        .frame(width: 460)
    }
}
