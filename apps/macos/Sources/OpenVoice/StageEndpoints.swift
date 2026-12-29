import Foundation
import Security

/// A stage the user can send to another server, their own or a paid cloud
/// model (docs/subsystems/cloud-provider.md).
enum Stage: String, CaseIterable, Identifiable, Codable {
    case asr, llm, mt, cua

    var id: String { rawValue }
    /// The host's settings: OPENVOICE_<name>_URL, _MODEL, _KEY.
    var envName: String { rawValue.uppercased() }

    @MainActor var label: String {
        switch self {
        case .asr: tr("Speech recognition", "语音识别")
        case .llm: tr("Text model (clean-up, summaries, Agent)", "文本模型（整理、摘要、Agent）")
        case .mt: tr("Translation", "翻译")
        case .cua: tr("Computer use model (Labs)", "电脑操作模型（实验室）")
        }
    }

    /// What the host sends to this stage's server.
    @MainActor var sends: String {
        switch self {
        case .asr: tr("the audio of everything you dictate, and your vocabulary",
                      "你听写的全部音频，以及你的词汇表")
        case .llm: tr("what you dictate for clean-up and summaries, and in Agent your questions, the conversation, any selected text and matching passages from your notes",
                      "需要整理和摘要的听写文字；在 Agent 中还有你的问题、对话记录、选中的文字和笔记中匹配的段落")
        case .mt: tr("everything you translate, and your vocabulary", "你翻译的全部内容，以及你的词汇表")
        case .cua: tr("what you ask the agent to do on this Mac, and screenshots and text of the apps it works in",
                      "你让 agent 在这台 Mac 上做的事，以及它操作的应用的截图和文字")
        }
    }
}

/// Where a stage runs when not on this Mac: the server and model, and the
/// host name the user agreed to send to. The API key is in the keychain.
struct StageEndpoint: Codable, Equatable {
    var url: String
    var model: String
    /// The server's host name when the user agreed; a different server asks again.
    var consentedHost: String
}

/// Editing stays in memory until Save. Returning to a previous URL never reloads its key or consent.
struct EndpointDraft {
    var url: String {
        didSet {
            if let base = StageEndpoints.baseURL(url), base == StageEndpoints.baseURL(oldValue) { return }
            key = ""
            consent = false
        }
    }
    var model: String
    var key: String
    var consent: Bool

    init(saved: StageEndpoint?, key: String) {
        url = saved?.url ?? ""
        model = saved?.model ?? ""
        let valid = StageEndpoints.baseURL(url, hasKey: !key.isEmpty) != nil
        let server = StageEndpoints.check(url: url, hasKey: !key.isEmpty)
        consent = valid && server?.host == saved?.consentedHost
        self.key = valid && (consent || server?.local == true) ? key : ""
    }
}

/// The stages the user sent to another server. The app's host gets them
/// as OPENVOICE_<STAGE>_URL, _MODEL and _KEY when it starts.
@MainActor
final class StageEndpoints: ObservableObject {
    static let shared = StageEndpoints()
    private static let defaultsKey = "stageEndpoints"

    @Published private(set) var endpoints: [Stage: StageEndpoint] = [:]

    private init() {
        if let data = UserDefaults.standard.data(forKey: Self.defaultsKey),
           let saved = try? JSONDecoder().decode([Stage: StageEndpoint].self, from: data) {
            endpoints = saved
        }
    }

    /// The server's host name and whether it is on this Mac, or nil for a URL
    /// the host would refuse: not http(s), or a key sent off this Mac without https.
    nonisolated static func check(url: String, hasKey: Bool) -> (host: String, local: Bool)? {
        guard let parts = URLComponents(string: url.trimmingCharacters(in: .whitespaces)),
              let scheme = parts.scheme?.lowercased(), ["http", "https"].contains(scheme),
              let host = parts.host, !host.isEmpty else { return nil }
        let local = ["127.0.0.1", "localhost", "::1", "[::1]"].contains(host.lowercased())
        if hasKey && !local && scheme != "https" { return nil }
        return (host, local)
    }

    /// The host appends /v1 to this base. Apply the same rules to new saves and discovery.
    nonisolated static func baseURL(_ input: String, hasKey: Bool = false) -> URL? {
        let text = input.trimmingCharacters(in: .whitespacesAndNewlines)
        guard text.rangeOfCharacter(from: .whitespacesAndNewlines.union(.controlCharacters)) == nil,
              !text.contains("\\"),
              let url = URL(string: text, encodingInvalidCharacters: false),
              var parts = URLComponents(url: url, resolvingAgainstBaseURL: false),
              check(url: text, hasKey: hasKey) != nil, let scheme = parts.scheme?.lowercased(),
              let host = parts.percentEncodedHost, !host.contains("%"),
              parts.percentEncodedUser == nil, parts.percentEncodedPassword == nil,
              parts.percentEncodedQuery == nil, parts.percentEncodedFragment == nil,
              parts.rangeOfPort == nil || parts.port.map({ (1...65535).contains($0) }) == true else { return nil }

        var path = parts.percentEncodedPath
        while path.hasSuffix("/") { path.removeLast() }
        if path.hasSuffix("/v1") { path.removeLast(3) }
        guard !path.hasSuffix("/v1"), !path.hasSuffix("/"),
              let decoded = path.removingPercentEncoding,
              decoded.rangeOfCharacter(from: .controlCharacters) == nil, !decoded.contains("\\"),
              !path.lowercased().contains("%2f"),
              !decoded.split(separator: "/").contains(where: { $0 == "." || $0 == ".." }),
              !["/chat/completions", "/audio/transcriptions", "/audio/translations", "/audio/speech",
                "/images/generations", "/v1/completions", "/v1/responses", "/v1/embeddings", "/v1/models",
                "/v1/audio/transcriptions/models", "/v1/embeddings/models", "/v1/audio/speech/models"]
                .contains(where: { decoded.lowercased().hasSuffix($0) }) else { return nil }

        parts.scheme = scheme
        parts.percentEncodedHost = host.lowercased()
        parts.port = parts.port == (scheme == "https" ? 443 : 80) ? nil : parts.port
        parts.percentEncodedPath = path
        return parts.url
    }

    nonisolated static func modelForSave(_ model: String, exactID: Data?) -> String {
        let trimmed = model.trimmingCharacters(in: .whitespaces)
        return !trimmed.isEmpty && exactID == Data(model.utf8) ? model : trimmed
    }

    nonisolated static func validKey(_ key: String) -> Bool {
        key.utf8.allSatisfy { (33...126).contains($0) }
    }

    /// Saves `stage`'s server; the host restarts with it. A server off this
    /// Mac needs `consent`. An empty key removes the stored one.
    func set(_ stage: Stage, url: String, model: String, key: String, consent: Bool, exactModelID: Data? = nil) -> String? {
        let model = Self.modelForSave(model, exactID: exactModelID)
        guard let base = Self.baseURL(url, hasKey: !key.isEmpty),
              let server = Self.check(url: base.absoluteString, hasKey: !key.isEmpty) else {
            return tr("Enter a valid HTTP or HTTPS base URL. A server off this Mac requires HTTPS when using an API key.",
                      "请输入有效的 HTTP 或 HTTPS 基础 URL。远程服务器使用 API 密钥时必须使用 HTTPS。")
        }
        guard !model.isEmpty else { return tr("Enter the model's name, as the server lists it.", "请输入服务器上的模型名称。") }
        guard Self.validKey(key) else { return tr("Check the API key format.", "请检查 API 密钥的格式。") }
        guard server.local || consent else {
            return tr("Tick the box to agree to send this to \(server.host).", "请勾选同意发送到 \(server.host)。")
        }
        Keychain.set(key.isEmpty ? nil : key, for: stage)
        endpoints[stage] = StageEndpoint(url: base.absoluteString, model: model, consentedHost: server.host)
        save()
        return nil
    }

    /// Back to this Mac; the stored key is deleted.
    func clear(_ stage: Stage) {
        Keychain.set(nil, for: stage)
        endpoints[stage] = nil
        save()
    }

    /// The host's environment for these stages.
    func environment() -> [String: String] {
        Self.environment(endpoints, keys: { Keychain.get(for: $0) }, localTextModel: HostSupervisor.hasLocalTextModel,
                         textPort: HostSupervisor.shared.server(of: .llm).port)
    }

    /// Whether translation, kept on this Mac, needs the local text model:
    /// the text model went to a server off this Mac, where translation may
    /// go only once the user agrees (moveTranslationToTheTextModel).
    nonisolated static func translationWaitsForTheLocalTextModel(_ endpoints: [Stage: StageEndpoint]) -> Bool {
        waitsForTheLocalTextModel(.mt, endpoints)
    }

    /// The same for any `stage` that never follows a text model off this Mac unasked: translation, computer use.
    nonisolated static func waitsForTheLocalTextModel(_ stage: Stage, _ endpoints: [Stage: StageEndpoint]) -> Bool {
        guard endpoints[stage] == nil, let llm = endpoints[.llm],
              let server = check(url: llm.url, hasKey: false) else { return false }
        return !server.local
    }

    /// Sends translation where the text model went, with its model and key;
    /// the user agreed in the Remove dialog, which says what it sends.
    func moveTranslationToTheTextModel() -> String? {
        guard let llm = endpoints[.llm] else {
            return tr("The text model server is no longer configured.", "文本模型服务器已取消配置。")
        }
        let key = Keychain.get(for: .llm) ?? ""
        return set(.mt, url: llm.url, model: llm.model, key: key, consent: true, exactModelID: Data(llm.model.utf8))
    }

    nonisolated static func environment(_ endpoints: [Stage: StageEndpoint], keys: (Stage) -> String?,
                                        localTextModel: Bool = true, textPort: Int = HostSupervisor.Service.llm.port) -> [String: String] {
        var environment: [String: String] = [:]
        for (stage, endpoint) in endpoints {
            // A server changed outside the app since consent isn't used.
            guard let server = check(url: endpoint.url, hasKey: keys(stage) != nil),
                  server.local || server.host == endpoint.consentedHost else { continue }
            environment["OPENVOICE_\(stage.envName)_URL"] = endpoint.url
            environment["OPENVOICE_\(stage.envName)_MODEL"] = endpoint.model
            if let key = keys(stage) { environment["OPENVOICE_\(stage.envName)_KEY"] = key }
        }
        // The host translates with the text model's server unless told otherwise: translation the user kept on
        // this Mac stays here when only the text model moved. Without the local text model it follows a text
        // model that is also on this Mac; one off this Mac it never follows unasked.
        if environment["OPENVOICE_LLM_URL"] != nil && environment["OPENVOICE_MT_URL"] == nil
            && (localTextModel || translationWaitsForTheLocalTextModel(endpoints)) {
            environment["OPENVOICE_MT_URL"] = "http://127.0.0.1:\(textPort)"
            environment["OPENVOICE_MT_MODEL"] = HostSupervisor.textModel
        }
        // Computer use sees the screen: without a server of its own it never follows a text model off this
        // Mac (the host would fall back to it), only the local one; a cloud one needs its own consent.
        if environment["OPENVOICE_CUA_URL"] == nil, let llm = environment["OPENVOICE_LLM_URL"],
           check(url: llm, hasKey: false)?.local == false {
            environment["OPENVOICE_CUA_URL"] = "http://127.0.0.1:\(textPort)"
            environment["OPENVOICE_CUA_MODEL"] = HostSupervisor.textModel
        }
        // Speech elsewhere: the fast local speech model would be a second, different recognizer.
        if environment["OPENVOICE_ASR_URL"] != nil { environment["OPENVOICE_ASR_FAST_URL"] = "none" }
        return environment
    }

    private func save() {
        UserDefaults.standard.set(try? JSONEncoder().encode(endpoints), forKey: Self.defaultsKey)
        HostSupervisor.shared.applyEndpoints()
    }
}

/// API keys, one per stage, in the login keychain: never in a settings file.
enum Keychain {
    private static let service = "dev.openvoice.app.stage-keys"

    static func get(for stage: Stage) -> String? {
        var query = base(stage)
        query[kSecReturnData as String] = true
        var item: CFTypeRef?
        guard SecItemCopyMatching(query as CFDictionary, &item) == errSecSuccess, let data = item as? Data else { return nil }
        return String(data: data, encoding: .utf8)
    }

    static func set(_ key: String?, for stage: Stage) {
        SecItemDelete(base(stage) as CFDictionary)
        guard let key else { return }
        var item = base(stage)
        item[kSecValueData as String] = Data(key.utf8)
        item[kSecAttrAccessible as String] = kSecAttrAccessibleWhenUnlockedThisDeviceOnly
        SecItemAdd(item as CFDictionary, nil)
    }

    private static func base(_ stage: Stage) -> [String: Any] {
        [kSecClass as String: kSecClassGenericPassword, kSecAttrService as String: service,
         kSecAttrAccount as String: stage.rawValue]
    }
}
