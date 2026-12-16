import Foundation
import Testing
@testable import OpenVoice

struct ComputerUseTests {
    @Test func defaultsAreBackgroundAndAskPerTask() {
        let settings = ComputerUseSettings()
        #expect(!settings.enabled)
        #expect(settings.input == .background)
        #expect(settings.approval == .task)
        #expect(settings.alwaysApps.isEmpty)
        #expect(Set(settings.options.keys) == ["enabled", "input", "approval", "apps"])
    }

    @Test func settingsFromBeforeLabsDecodeToDefaults() throws {
        #expect(try JSONDecoder().decode(ComputerUseSettings.self, from: Data("{}".utf8)) == ComputerUseSettings())
    }

    @Test func optionsCarryAlwaysApps() {
        var settings = ComputerUseSettings()
        settings.alwaysApps = ["com.apple.mail"]
        #expect(settings.options["apps"] as? [String] == ["com.apple.mail"])
    }

    @Test func environmentOnlyWhenEnabledWithEngine() throws {
        func env(_ settings: ComputerUseSettings) -> [String: String] {
            HostSupervisor.hostEnvironment(speech: .qwen, endpoints: [:], computer: settings)
        }
        var settings = ComputerUseSettings()
        settings.enginePython = "/nonexistent/python"
        #expect(env(settings)["OPENVOICE_LABS"] == nil)  // off
        settings.enabled = true
        #expect(env(settings)["OPENVOICE_LABS"] == nil)  // on, missing path
        #expect(env(settings)["OPENVOICE_CUA_PYTHON"] == nil)
        let file = FileManager.default.temporaryDirectory.appending(path: "cua-python-\(UUID().uuidString)")
        try Data().write(to: file)
        defer { try? FileManager.default.removeItem(at: file) }
        settings.enginePython = file.path
        #expect(env(settings)["OPENVOICE_LABS"] == "1")
        #expect(env(settings)["OPENVOICE_CUA_PYTHON"] == file.path)
    }

    @MainActor @Test func listenStartOptionsIncludeComputer() throws {
        var settings = ComputerUseSettings()
        settings.enabled = true
        settings.alwaysApps = ["com.apple.mail"]
        let session = HostListenSession(hostBaseURL: URL(string: "http://127.0.0.1:9")!, mode: .respond, outputLanguage: nil,
                                        endSilenceMs: 512, dictionary: [], speed: "accurate", cleanUp: false,
                                        computer: settings.options) { _ in }
        defer { session.cancel() }
        let start = try #require(JSONSerialization.jsonObject(with: Data(session.startMessage.utf8)) as? [String: Any])
        let options = try #require(start["options"] as? [String: Any])
        #expect(NSDictionary(dictionary: try #require(options["computer"] as? [String: Any])) == NSDictionary(dictionary: settings.options))
    }

    @MainActor @Test func computerUseNeverFollowsACloudTextModel() {
        let cloud = StageEndpoint(url: "https://api.example.com", model: "big", consentedHost: "api.example.com")
        let env = StageEndpoints.environment([.llm: cloud], keys: { $0 == .llm ? "sk-test" : nil })
        #expect(env["OPENVOICE_CUA_URL"] == "http://127.0.0.1:8101")
        #expect(env["OPENVOICE_CUA_MODEL"] == HostSupervisor.textModel)
        #expect(env["OPENVOICE_CUA_KEY"] == nil)
        let own = StageEndpoint(url: "https://cua.example.com", model: "c", consentedHost: "cua.example.com")
        #expect(StageEndpoints.environment([.llm: cloud, .cua: own], keys: { _ in nil })["OPENVOICE_CUA_URL"] == "https://cua.example.com")
    }

    @MainActor @Test func computerStageIsAnEndpointStage() {
        #expect(Stage.cua.envName == "CUA")
        let env = StageEndpoints.environment(
            [.cua: StageEndpoint(url: "http://127.0.0.1:9000", model: "m", consentedHost: "127.0.0.1")], keys: { _ in nil })
        #expect(env["OPENVOICE_CUA_URL"] == "http://127.0.0.1:9000")
    }
}
