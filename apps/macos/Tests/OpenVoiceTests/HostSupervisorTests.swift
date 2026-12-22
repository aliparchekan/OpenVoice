import Foundation
import Testing
@testable import OpenVoice

struct HostSupervisorTests {
    @Test func textStartupRespectsHotkeysEndpointsAndRetainedServices() {
        func policy(_ clean: Bool, _ keys: Bool, _ remote: Set<Stage> = [], installed: Bool = true,
                    kept: Bool = false) -> HostSupervisor.TextStartup {
            HostSupervisor.textStartup(cleanUp: clean, hotkeys: keys, elsewhere: remote, installed: installed, kept: kept)
        }
        #expect(policy(true, true) == .afterSpeech)
        #expect(policy(true, false) == .afterSpeech)
        #expect(policy(false, true) == .afterSpeech)
        #expect(policy(false, false) == .deferred)
        #expect(policy(false, false, kept: true) == .probeNow)
        #expect(policy(false, false, installed: false) == .probeNow)
        #expect(policy(true, true, [.llm]) == .afterSpeech)
        #expect(policy(true, true, [.llm, .mt]) == .deferred)
        #expect(policy(true, false, [.llm]) == .deferred)
    }

    @Test func probesQuicklyAtLaunchThenBacksOff() {
        #expect(HostSupervisor.probeInterval(after: .zero) == .milliseconds(100))
        #expect(HostSupervisor.probeInterval(after: .seconds(5)) == .milliseconds(250))
        #expect(HostSupervisor.probeInterval(after: .seconds(15)) == .seconds(1))
    }

    /// Transcribe waits only for speech; Translate and Agent for the text
    /// model too, since without it nothing is pasted.
    @Test func eachModeWaitsForTheModelsItNeeds() {
        #expect(HostSupervisor.needed(for: .transcribe, fast: false) == [.asr])
        #expect(HostSupervisor.needed(for: .transcribe, fast: true) == [.asrFast])
        #expect(HostSupervisor.needed(for: .translate, fast: false) == [.asr, .llm])
        #expect(HostSupervisor.needed(for: .respond, fast: true) == [.asrFast, .llm])
        // A stage sent to another server (Model tab) waits for no model on this Mac.
        #expect(HostSupervisor.needed(for: .transcribe, fast: false, elsewhere: [.asr]) == [])
        #expect(HostSupervisor.needed(for: .respond, fast: false, elsewhere: [.llm]) == [.asr])
        #expect(HostSupervisor.needed(for: .translate, fast: false, elsewhere: [.llm]) == [.asr, .llm])  // translation stays here
        #expect(HostSupervisor.needed(for: .translate, fast: false, elsewhere: [.asr, .mt]) == [])
    }

    @Test func aSessionWaitsUntilItsModelsAnswer() {
        let speech: [HostSupervisor.Service] = [.asr], both: [HostSupervisor.Service] = [.asr, .llm]
        #expect(HostSupervisor.wait(for: speech, in: [.asr: .starting]) == .loading(.asr))
        #expect(HostSupervisor.wait(for: speech, in: [.asr: .notDownloaded]) == .notDownloaded(.asr))
        #expect(HostSupervisor.wait(for: speech, in: [.asr: .downloading]) == .notDownloaded(.asr))
        #expect(HostSupervisor.wait(for: speech, in: [.asr: .failed("x")]) == .failed(.asr))
        #expect(HostSupervisor.wait(for: speech, in: [.asr: .running, .llm: .starting]) == nil)  // Transcribe goes ahead
        #expect(HostSupervisor.wait(for: both, in: [.asr: .running, .llm: .starting]) == .loading(.llm))
        // Models the app doesn't run (no runtime inside, or already running) are the host's to report.
        #expect(HostSupervisor.wait(for: both, in: [.asr: .external, .llm: .external]) == nil)
        #expect(HostSupervisor.wait(for: both, in: [:]) == nil)
    }

    @Test func onlyThisAppsPythonIsTakenForALeftover() {
        let prefix = "/Applications/OpenVoice.app/Contents/Resources/host/python/"
        #expect(HostSupervisor.isPython(prefix + "bin/python3.12", under: prefix))
        #expect(!HostSupervisor.isPython("/Users/me/OpenVoice/.venv/bin/python3", under: prefix))
        #expect(!HostSupervisor.isPython("/Volumes/OpenVoice/OpenVoice.app/Contents/Resources/host/python/bin/python3.12", under: prefix))
    }

    @Test func onlyAnOpenVoiceHostsCapabilitiesPass() {
        func passes(_ json: String) -> Bool { HostSupervisor.isOpenVoiceHost(Data(json.utf8)) }
        #expect(passes(#"{"contract": "0.7", "modes": ["polish", "raw"], "speeds": ["accurate"]}"#))
        #expect(!passes(#"{"status": "ok"}"#))
        #expect(!passes(#"{"contract": "", "modes": ["polish"]}"#))
        #expect(!passes(#"{"contract": 7, "modes": ["polish"]}"#))
        #expect(!passes(#"{"contract": "0.7"}"#))
        #expect(!passes(#"["contract", "modes"]"#))
        #expect(!passes("<html>OK</html>"))
        #expect(!passes(""))
    }

    @Test func aModelIsDownloadedOnlyWithAllItsWeights() throws {
        let dir = FileManager.default.temporaryDirectory.appending(path: "ov-snapshot-\(UUID().uuidString)")
        defer { try? FileManager.default.removeItem(at: dir) }
        try FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
        func write(_ name: String, _ text: String = "x") throws { try Data(text.utf8).write(to: dir.appending(path: name)) }

        #expect(!HostSupervisor.isComplete(dir))
        try write("config.json")
        #expect(!HostSupervisor.isComplete(dir))
        try write("model.safetensors")
        #expect(HostSupervisor.isComplete(dir))

        try write("model.safetensors.index.json",
                  #"{"weight_map": {"a": "model-00001-of-00002.safetensors", "b": "model-00002-of-00002.safetensors"}}"#)
        try write("model-00001-of-00002.safetensors")
        #expect(!HostSupervisor.isComplete(dir))
        // A file still downloading: a link to a blob that isn't there yet.
        try FileManager.default.createSymbolicLink(at: dir.appending(path: "model-00002-of-00002.safetensors"),
                                                   withDestinationURL: dir.appending(path: "blob.incomplete"))
        #expect(!HostSupervisor.isComplete(dir))
        try write("blob.incomplete")
        #expect(HostSupervisor.isComplete(dir))
    }

    @Test func aLogKeepsItsEnd() throws {
        let url = FileManager.default.temporaryDirectory.appending(path: "ov-log-\(UUID().uuidString).log")
        defer { try? FileManager.default.removeItem(at: url) }
        try Data("0123456789".utf8).write(to: url)
        HostSupervisor.trim(url, to: 20)
        #expect(try String(contentsOf: url, encoding: .utf8) == "0123456789")
        HostSupervisor.trim(url, to: 4)
        #expect(try String(contentsOf: url, encoding: .utf8) == "6789")
    }
}
