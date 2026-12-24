import Foundation
import Testing
@testable import OpenVoice

struct StageEndpointsTests {
    @Test @MainActor func serverSummaryOmitsCredentialsFromLegacyURLs() {
        let legacy = "https://fixture:fixture-only@api.example.com/api?token=fixture-only#draft"
        let models = ModelsView()
        #expect(models.serverLabel(legacy, "model") == "api.example.com · model")
        #expect(!models.serverLabel("broken fixture-only", "model").contains("fixture-only"))
        #expect(models.serverLabel("https://api.example.com/api/v1/", "model") == "https://api.example.com/api · model")
    }

    @Test(arguments: [
        ("https://api.example.com", "https://api.example.com"),
        ("https://api.example.com/", "https://api.example.com"),
        ("https://api.example.com/v1", "https://api.example.com"),
        (" HTTPS://API.example.com:443/v1/ ", "https://api.example.com"),
        ("https://openrouter.ai/api/v1", "https://openrouter.ai/api"),
        ("https://api.example.com/team%20one/v1/", "https://api.example.com/team%20one"),
        ("http://127.0.0.1:11434/v1", "http://127.0.0.1:11434"),
        ("http://[::1]:11434/v1", "http://[::1]:11434"),
    ])
    func normalizesBaseURL(_ input: String, _ expected: String) {
        #expect(StageEndpoints.baseURL(input, hasKey: true)?.absoluteString == expected)
        #expect(StageEndpoints.baseURL(expected, hasKey: true)?.absoluteString == expected)
    }

    @Test(arguments: [
        "", "api.example.com", "ftp://api.example.com", "https:///v1", "https://api.example.com:99999",
        "https://user:pass@api.example.com", "https://%FF@api.example.com",
        "https://api.example.com?", "https://api.example.com/?%FF", "https://api.example.com/#",
        "https://api.example.com/api/v1/chat/completions/", "https://api.example.com/v1/audio/transcriptions",
        "https://openrouter.ai/api/v1/audio/transcriptions/models",
        "https://api.example.com/v1/embeddings/models", "https://api.example.com/v1/audio/speech/models/",
        "https://api.example.com/v1/models", "https://api.example.com/v1/v1", "https://api.example.com/a b",
        "https://api.example.com/path/%2e%2e/v1", "https://api.example.com/path%2fother/v1",
    ])
    func rejectsUnsafeURLsAndFullEndpoints(_ url: String) {
        #expect(StageEndpoints.baseURL(url) == nil)
    }

    @Test func remoteHTTPRequiresAnEmptyKey() {
        let url = "http://192.168.1.20:8000/v1"
        #expect(StageEndpoints.baseURL(url, hasKey: true) == nil)
        #expect(StageEndpoints.baseURL(url)?.absoluteString == "http://192.168.1.20:8000")
    }

    @Test func savedKeysUseTheDiscoveryFormat() {
        #expect(StageEndpoints.validKey(""))
        #expect(StageEndpoints.validKey("fixture-key_+/="))
        #expect(!StageEndpoints.validKey("fixture key"))
        #expect(!StageEndpoints.validKey("fixture\nkey"))
        #expect(!StageEndpoints.validKey("fixture-密钥"))
    }

    @Test func equivalentEditsKeepTheDraftKeyAndConsent() {
        let saved = StageEndpoint(url: "https://api.example.com/team", model: "text", consentedHost: "api.example.com")
        var draft = EndpointDraft(saved: saved, key: "test-key")
        draft.url = "https://API.example.com:443/team/v1/"
        #expect(draft.key == "test-key" && draft.consent)
    }

    @Test func aLegacyURLStillLoadsButItsCredentialsAreNotRestoredInAnEdit() {
        let url = "https://api.example.com/team?legacy=1"
        let saved = StageEndpoint(url: url, model: "text", consentedHost: "api.example.com")
        let env = StageEndpoints.environment([.llm: saved], keys: { $0 == .llm ? "test-key" : nil })
        #expect(env["OPENVOICE_LLM_URL"] == url)
        #expect(env["OPENVOICE_LLM_KEY"] == "test-key")

        let draft = EndpointDraft(saved: saved, key: "test-key")
        #expect(draft.url == url && draft.model == "text")
        #expect(draft.key.isEmpty && !draft.consent)
    }

    @Test(arguments: [
        "", "https://api.example.co/team", "https://api.example.com:8443/team",
        "http://api.example.com/team", "https://api.example.com/another-team",
    ])
    func changedServerClearsCredentialsEvenWhenTheOriginalURLReturns(_ newURL: String) {
        let saved = StageEndpoint(url: "https://api.example.com/team", model: "text", consentedHost: "api.example.com")
        var draft = EndpointDraft(saved: saved, key: "test-key")
        draft.url = newURL
        #expect(draft.key.isEmpty && !draft.consent)
        draft.url = saved.url
        #expect(draft.key.isEmpty && !draft.consent)
    }

    @Test func discardingOneStageDraftLeavesTheSavedStagesIntact() {
        let saved: [Stage: StageEndpoint] = [
            .llm: .init(url: "https://api.example.com/team", model: "text", consentedHost: "api.example.com"),
            .mt: .init(url: "https://mt.example.com", model: "translation", consentedHost: "mt.example.com"),
        ]
        do {
            var draft = EndpointDraft(saved: saved[.llm], key: "text-key")
            draft.url = "https://other.example.com"
            draft.model = "edited"
            draft.key = "new-key"
            #expect(!draft.consent)
        }
        let env = StageEndpoints.environment(saved, keys: { $0 == .llm ? "text-key" : "mt-key" })
        #expect(env["OPENVOICE_LLM_URL"] == "https://api.example.com/team")
        #expect(env["OPENVOICE_LLM_MODEL"] == "text" && env["OPENVOICE_LLM_KEY"] == "text-key")
        #expect(env["OPENVOICE_MT_MODEL"] == "translation" && env["OPENVOICE_MT_KEY"] == "mt-key")
    }

    @Test func aKeyLeavesThisMacOnlyOverHttps() {
        #expect(StageEndpoints.check(url: "https://api.example.com/v1x", hasKey: true)! == ("api.example.com", false))
        #expect(StageEndpoints.check(url: "http://192.168.1.20:8000", hasKey: true) == nil)
        #expect(StageEndpoints.check(url: "http://192.168.1.20:8000", hasKey: false)! == ("192.168.1.20", false))
        #expect(StageEndpoints.check(url: "http://localhost:9000", hasKey: true)! == ("localhost", true))
        #expect(StageEndpoints.check(url: "ftp://x.com", hasKey: false) == nil)
        #expect(StageEndpoints.check(url: "api.example.com", hasKey: false) == nil)
    }

    @Test func theHostGetsEachStagesServerModelAndKey() {
        let env = StageEndpoints.environment(
            [.asr: StageEndpoint(url: "https://speech.example.com", model: "whisper-1", consentedHost: "speech.example.com")],
            keys: { $0 == .asr ? "sk-test" : nil })
        #expect(env == ["OPENVOICE_ASR_URL": "https://speech.example.com", "OPENVOICE_ASR_MODEL": "whisper-1",
                        "OPENVOICE_ASR_KEY": "sk-test", "OPENVOICE_ASR_FAST_URL": "none"])
    }

    @Test func aServerTheUserDidNotAgreeToIsNotUsed() {
        let env = StageEndpoints.environment(
            [.llm: StageEndpoint(url: "https://other.example.com", model: "m", consentedHost: "api.example.com")], keys: { _ in nil })
        #expect(env.isEmpty)
    }

    @Test func translationStaysOnThisMacWhenOnlyTheTextModelMoves() {
        let env = StageEndpoints.environment(
            [.llm: StageEndpoint(url: "https://api.example.com", model: "m", consentedHost: "api.example.com")], keys: { _ in nil })
        #expect(env["OPENVOICE_MT_URL"] == "http://127.0.0.1:8101" && env["OPENVOICE_MT_MODEL"] == HostSupervisor.textModel)
    }

    @Test func withoutTheLocalTextModelTranslationFollowsATextModelOnThisMac() {
        let env = StageEndpoints.environment(
            [.llm: StageEndpoint(url: "http://localhost:11434/v1", model: "m", consentedHost: "localhost")],
            keys: { _ in nil }, localTextModel: false)
        #expect(env["OPENVOICE_MT_URL"] == nil && env["OPENVOICE_LLM_URL"] == "http://localhost:11434/v1")
    }

    @Test func withoutTheLocalTextModelTranslationStillNeverLeavesWithoutConsent() {
        let env = StageEndpoints.environment(
            [.llm: StageEndpoint(url: "https://api.example.com", model: "m", consentedHost: "api.example.com")],
            keys: { _ in nil }, localTextModel: false)
        #expect(env["OPENVOICE_MT_URL"] == "http://127.0.0.1:8101")
        #expect(StageEndpoints.translationWaitsForTheLocalTextModel(
            [.llm: StageEndpoint(url: "https://api.example.com", model: "m", consentedHost: "api.example.com")]))
        #expect(!StageEndpoints.translationWaitsForTheLocalTextModel(
            [.llm: StageEndpoint(url: "http://localhost:11434/v1", model: "m", consentedHost: "localhost")]))
        #expect(!StageEndpoints.translationWaitsForTheLocalTextModel(
            [.llm: StageEndpoint(url: "https://api.example.com", model: "m", consentedHost: "api.example.com"),
             .mt: StageEndpoint(url: "https://api.example.com", model: "m", consentedHost: "api.example.com")]))
    }

    @Test func aModelsSizeCountsLinkedFilesOnce() throws {
        let dir = FileManager.default.temporaryDirectory.appending(path: UUID().uuidString)
        try FileManager.default.createDirectory(at: dir.appending(path: "blobs"), withIntermediateDirectories: true)
        try FileManager.default.createDirectory(at: dir.appending(path: "snapshots"), withIntermediateDirectories: true)
        try Data(count: 1 << 20).write(to: dir.appending(path: "blobs/abc"))
        try FileManager.default.createSymbolicLink(atPath: dir.appending(path: "snapshots/model.safetensors").path,
                                                   withDestinationPath: "../blobs/abc")
        defer { try? FileManager.default.removeItem(at: dir) }
        let size = HostSupervisor.size(of: dir)
        #expect(size >= 1 << 20 && size < 2 << 20)
    }
}
