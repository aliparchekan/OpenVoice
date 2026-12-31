import Foundation
import Testing
@testable import OpenVoice

struct ComputerUseTests {
    @Test func defaultsAreOffAndBackground() {
        let settings = ComputerUseSettings()
        #expect(!settings.enabled)
        #expect(settings.input == .background)
        #expect(settings.alwaysApps.isEmpty)
        // The host refuses a key it does not know, `approval` included: every task asks.
        #expect(Set(settings.options.keys) == ["enabled", "input", "apps"])
    }

    /// A file saved by a build that had an approval setting still loads, and nothing of it is sent.
    @Test func aSavedApprovalIsIgnored() throws {
        let saved = Data(#"{"enabled": true, "approval": "auto", "alwaysApps": ["com.apple.mail"]}"#.utf8)
        let settings = try JSONDecoder().decode(ComputerUseSettings.self, from: saved)
        #expect(settings.enabled && settings.alwaysApps == ["com.apple.mail"])
        #expect(Set(settings.options.keys) == ["enabled", "input", "apps"])
        #expect(!String(decoding: try JSONEncoder().encode(settings), as: UTF8.self).contains("approval"))
    }

    @Test func settingsFromBeforeLabsDecodeToDefaults() throws {
        #expect(try JSONDecoder().decode(ComputerUseSettings.self, from: Data("{}".utf8)) == ComputerUseSettings())
    }

    /// A host that doesn't know `computer` rejects the whole request, so it is sent only to one that offers it.
    @Test func theOptionIsSentOnlyWhenOnAndTheHostOffersIt() {
        var settings = ComputerUseSettings()
        #expect(settings.sent(hostOffers: true, modelReady: true) == nil)  // off
        settings.enabled = true
        #expect(settings.sent(hostOffers: false, modelReady: true) == nil)
        #expect(settings.sent(hostOffers: true, modelReady: false) == nil)
        #expect(settings.sent(hostOffers: true, modelReady: true)?["enabled"] as? Bool == true)
        #expect(HostStatus.offersComputerUse(Data(#"{"computer": {"enabled": true}}"#.utf8)))
        for other in [#"{"computer": {"enabled": false}}"#, #"{"tools": {"enabled": true}}"#, #"{"computer": true}"#, "not json"] {
            #expect(!HostStatus.offersComputerUse(Data(other.utf8)))
        }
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

    /// A release has the engine inside: no path is needed. A path that is given wins, and one that is wrong
    /// turns computer use off rather than running another engine than the one named.
    @Test func theBundledEngineIsUsedUnlessAPathIsGiven() throws {
        var settings = ComputerUseSettings()
        #expect(settings.hostEnvironment(bundled: "/app/python3").isEmpty)  // off
        settings.enabled = true
        #expect(settings.hostEnvironment(bundled: "/app/python3") == ["OPENVOICE_LABS": "1", "OPENVOICE_CUA_PYTHON": "/app/python3"])
        #expect(settings.hostEnvironment(bundled: nil).isEmpty)
        settings.enginePython = "/bin/sh"
        #expect(settings.hostEnvironment(bundled: "/app/python3")["OPENVOICE_CUA_PYTHON"] == "/bin/sh")
        settings.enginePython = "/nonexistent/python"
        #expect(settings.hostEnvironment(bundled: "/app/python3").isEmpty)
    }

    /// Builds without the engine (Rust host only, or from before it was bundled) don't claim to have it.
    @Test func theBundledEngineIsFoundInTheHostsPython() throws {
        let host = FileManager.default.temporaryDirectory.appending(path: "host-\(UUID().uuidString)")
        defer { try? FileManager.default.removeItem(at: host) }
        let packages = host.appending(path: "python/lib/python3.12/site-packages")
        try FileManager.default.createDirectory(at: packages, withIntermediateDirectories: true)
        #expect(HostSupervisor.engine(in: host) == nil)
        try FileManager.default.createDirectory(at: packages.appending(path: "computer_use"), withIntermediateDirectories: true)
        #expect(HostSupervisor.engine(in: host) == host.appending(path: "python/bin/python3").path)
        #expect(HostSupervisor.engine(in: nil) == nil)
    }

    /// The engine's command ends the same way, with 1, when it failed and when a permission is still missing; only
    /// then has it printed what it found. Given both, it opens no guide, so the app has to say so.
    @Test func setUpTellsWhatCameOfIt() async throws {
        func ends(_ script: String) async throws -> ComputerUseSettings.Permissions {
            let python = FileManager.default.temporaryDirectory.appending(path: "python-\(UUID().uuidString)")
            try Data("#!/bin/sh\n\(script)\n".utf8).write(to: python)
            defer { try? FileManager.default.removeItem(at: python) }
            try FileManager.default.setAttributes([.posixPermissions: 0o755], ofItemAtPath: python.path)
            return await ComputerUseSettings.askForPermissions(python: python.path)
        }
        #expect(try await ends(#"echo '{"accessibility":true,"screenCapture":true}'"#) == .given)
        #expect(try await ends(#"echo '{"accessibility":false,"screenCapture":true}'; echo missing >&2; exit 1"#) == .missing(helper: nil))
        // Newer macOS takes no app dragged into its lists: with the helper's path, the app can say how to add it with +.
        #expect(try await ends(#"echo '{"accessibility":false,"executable":"/a b/Jiuwen CUA.app/Contents/MacOS/driver"}'; exit 1"#)
                == .missing(helper: "/a b/Jiuwen CUA.app"))
        #expect(try await ends(#"echo '{"accessibility":false,"executable":"/usr/bin/driver"}'; exit 1"#) == .missing(helper: nil))
        #expect(try await ends("echo 'No module named computer_use' >&2; exit 1") == .failed)
        #expect(await ComputerUseSettings.askForPermissions(python: "/nonexistent/python") == .failed)
        // The command itself, on a stand-in for the engine's function: it returns its result, and doesn't exit with it.
        func command(returning result: Int) -> String {
            """
            exec /usr/bin/python3 -c 'import sys, types
            m = types.ModuleType("computer_use_native_tools.native")
            m.permissions_cli = lambda: print("{}", flush=True) or \(result)
            sys.modules["computer_use_native_tools"] = types.ModuleType("computer_use_native_tools")
            sys.modules["computer_use_native_tools.native"] = m
            exec(sys.argv[1])' "$3"
            """
        }
        #expect(try await ends(command(returning: 0)) == .given)
        #expect(try await ends(command(returning: 1)) == .missing(helper: nil))
        // The host's token and keys are not the engine's business.
        setenv("OPENVOICE_SETUP_TEST", "secret", 1)
        defer { unsetenv("OPENVOICE_SETUP_TEST") }
        #expect(try await ends(#"[ -z "$OPENVOICE_SETUP_TEST" ] && [ -n "$HOME" ] && echo '{}'"#) == .given)
    }

    @MainActor @Test func thePermissionStepsFollowTheMacsLists() {
        #expect(!ComputerUseSettings.permissionSteps(choosesApps: true).contains("drag it"))
        #expect(ComputerUseSettings.permissionSteps(choosesApps: true).contains("Choose Apps"))
        #expect(ComputerUseSettings.permissionSteps(choosesApps: false).contains("drag it"))
        #expect(!ComputerUseSettings.permissionSteps(choosesApps: false).contains("Choose Apps"))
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
        // The local text model's port: another one while the talk window's worker runs it.
        let talking = StageEndpoints.environment([.llm: cloud], keys: { _ in "sk-test" }, textPort: 8107)
        #expect(talking["OPENVOICE_CUA_URL"] == "http://127.0.0.1:8107" && talking["OPENVOICE_MT_URL"] == "http://127.0.0.1:8107")
        let env = StageEndpoints.environment([.llm: cloud], keys: { $0 == .llm ? "sk-test" : nil })
        #expect(env["OPENVOICE_CUA_URL"] == "http://127.0.0.1:8101")
        #expect(env["OPENVOICE_CUA_MODEL"] == HostSupervisor.textModel)
        #expect(env["OPENVOICE_CUA_KEY"] == nil)
        let own = StageEndpoint(url: "https://cua.example.com", model: "c", consentedHost: "cua.example.com")
        #expect(StageEndpoints.environment([.llm: cloud, .cua: own], keys: { _ in nil })["OPENVOICE_CUA_URL"] == "https://cua.example.com")
    }

    /// With the text model off this Mac, computer use waits for the local one it stays on (#384 review).
    @Test func computerUseWaitsForTheLocalModelItStaysOn() {
        let cloud = StageEndpoint(url: "https://api.example.com", model: "big", consentedHost: "api.example.com")
        let local = StageEndpoint(url: "http://127.0.0.1:9000", model: "m", consentedHost: "127.0.0.1")
        func wait(_ endpoints: [Stage: StageEndpoint], _ state: HostSupervisor.State) -> HostSupervisor.Wait? {
            HostSupervisor.computerUseWait(endpoints, in: [.llm: state])
        }
        #expect(wait([.llm: cloud], .notDownloaded) == .notDownloaded(.llm))
        #expect(wait([.llm: cloud], .starting) == .loading(.llm))
        #expect(wait([.llm: cloud], .running) == nil)
        // A model of its own, or a text model on this Mac: the local one isn't needed.
        #expect(wait([.llm: cloud, .cua: local], .notDownloaded) == nil)
        #expect(wait([.llm: local], .notDownloaded) == nil)
    }

    @MainActor @Test func computerStageIsAnEndpointStage() {
        #expect(Stage.cua.envName == "CUA")
        let env = StageEndpoints.environment(
            [.cua: StageEndpoint(url: "http://127.0.0.1:9000", model: "m", consentedHost: "127.0.0.1")], keys: { _ in nil })
        #expect(env["OPENVOICE_CUA_URL"] == "http://127.0.0.1:9000")
    }

    @Test @MainActor func parsesTaskAndStepEvents() {
        func event(_ json: String) -> HostListenSession.Event? {
            let object = try! JSONSerialization.jsonObject(with: Data(json.utf8)) as! [String: Any]
            return HostListenSession.taskEvent(object)
        }
        #expect(event(#"{"type":"task","state":"started","text":"Open Mail"}"#) == .taskStarted("Open Mail"))
        #expect(event(#"{"type":"step","n":2,"app":"Mail","action":"click","text":"Click Compose"}"#) == .taskStep("Click Compose"))
        #expect(event(#"{"type":"task","state":"ended","text":"Done","status":"done","always_apps":["com.apple.mail"]}"#)
                == .taskEnded(status: "done", text: "Done", alwaysApps: ["com.apple.mail"]))
        #expect(event(#"{"type":"confirm","id":"c1","label":"Use Mail?","kind":"app","choices":["session","always","no"],"timeout_s":120}"#)
                == .choiceRequest(id: "c1", kind: "app", label: "Use Mail?", choices: ["session", "always", "no"], timeoutSeconds: 120))
        // An MCP confirm has neither kind nor choices: it stays a confirmRequest.
        #expect(event(#"{"type":"confirm","id":"c2","label":"mac: open_url","timeout_s":60}"#) == nil)
        // The typed-ask stream carries the same events by name.
        #expect(HostRespond.event("step", data: #"{"text":"Click Compose"}"#) == .step("Click Compose"))
    }

    @Test @MainActor func choiceCardOffersHostChoices() {
        func labels(_ kind: String, _ choices: [String]) -> [String] {
            AgentChat.choiceButtons(kind: kind, choices: choices).map(\.label)
        }
        #expect(labels("app", ["session", "always", "no"]) == ["This session", "Always", "No"])
        #expect(labels("plan", ["yes", "no"]) == ["Do it", "Don't"])
        #expect(labels("action", ["yes", "no"]) == ["Do it", "Don't"])
        #expect(AgentChat.choiceButtons(kind: "app", choices: ["session", "always", "no"]).map(\.choice) == ["session", "always", "no"])
    }

    @Test func alwaysAppsSavedOnTaskEnd() {
        var settings = ComputerUseSettings()
        settings.alwaysApps = ["com.apple.mail"]
        settings.merge(alwaysApps: ["com.apple.notes", "com.apple.mail", "com.apple.notes"])
        #expect(settings.alwaysApps == ["com.apple.mail", "com.apple.notes"])
    }

    /// The host rejects options with an id outside its pattern or more than 100 apps, which would fail every
    /// Agent start: such ids are never kept, and options drop any saved before this check.
    @Test func badAlwaysAppsAreDroppedAndCapped() {
        var settings = ComputerUseSettings()
        settings.merge(alwaysApps: ["com.apple.mail", "com.odd app/x", "", String(repeating: "a", count: 201)])
        #expect(settings.alwaysApps == ["com.apple.mail"])
        settings.alwaysApps = ["bad id!"] + (0..<120).map { "com.example.app\($0)" }
        let apps = settings.options["apps"] as? [String] ?? []
        #expect(apps.count == 100 && !apps.contains("bad id!") && apps.first == "com.example.app0")
        settings.alwaysApps = (0..<100).map { "com.example.app\($0)" }
        settings.merge(alwaysApps: ["com.example.more"])
        #expect(settings.alwaysApps.count == 100)
    }

    @Test func silenceTimerOffWhileTaskRuns() {
        for cue in [DictationController.SilenceCue.start, .speechEnd, .speechDropped, .confirmAnswered, .answerDelta, .answerDone] {
            #expect(DictationController.silenceDelay(after: cue, mode: .respond, taskRunning: true) == nil)
        }
        #expect(DictationController.silenceDelay(after: .taskEnded, mode: .respond) == .seconds(30))
        #expect(DictationController.silenceDelay(after: .speechEnd, mode: .respond) == .seconds(90))
    }
}
