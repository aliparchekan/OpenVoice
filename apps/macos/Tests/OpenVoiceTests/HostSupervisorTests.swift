import Foundation
import Testing
@testable import OpenVoice

struct HostSupervisorTests {
    /// A computer-use task keeps its whole history (for the prefix cache), so with computer use on the text model
    /// gets four times the context and a cache to match; everyone else keeps today's 4096 tokens and 1 GiB.
    @Test func theTextModelHasRoomForATaskOnlyWithComputerUseOn() {
        func value(_ args: [String], _ flag: String) -> String? { args.firstIndex(of: flag).map { args[$0 + 1] } }
        let off = HostSupervisor.textModelArguments(computerUse: false)
        let on = HostSupervisor.textModelArguments(computerUse: true)
        #expect(value(off, "--max-model-len") == "4096" && value(off, "--kv-cache-memory-bytes") == "1073741824")
        #expect(value(on, "--max-model-len") == "16384" && value(on, "--kv-cache-memory-bytes") == "4294967296")
        #expect(off.contains("--enable-auto-tool-choice") && on.contains("--enable-auto-tool-choice"))
        // With the talk window on, one worker runs the text model: it gets the same room.
        func talk(_ on: Bool) -> [String] {
            HostSupervisor.talkArguments(speech: "s", text: "t", voice: "v", host: "h", computerUse: on)
        }
        #expect(value(talk(false), "--context") == "4096" && value(talk(true), "--context") == "16384")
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

    /// Homebrew's ffmpeg is found in an app opened from Finder (#359).
    @Test func theHostsPathHasHomebrewsFolders() {
        let finder = "/usr/bin:/bin:/usr/sbin:/sbin", both = "/opt/homebrew/bin:/usr/local/bin:"
        #expect(HostSupervisor.hostPath(finder) == both + finder)
        #expect(HostSupervisor.hostPath(nil) == both + finder)
        // A folder already there keeps its place.
        #expect(HostSupervisor.hostPath("/usr/bin:/usr/local/bin") == "/opt/homebrew/bin:/usr/bin:/usr/local/bin")
        #expect(HostSupervisor.hostPath(both + finder) == both + finder)
    }

    /// The Rust host runs only when chosen and bundled, and the Python host
    /// takes over when it keeps stopping (#318).
    @Test func theRustHostRunsOnlyWhenChosenAndBundled() {
        #expect(HostSupervisor.host(chosen: .python, rustBundled: true, fellBack: false) == .python)
        #expect(HostSupervisor.host(chosen: .rust, rustBundled: true, fellBack: false) == .rust)
        #expect(HostSupervisor.host(chosen: .rust, rustBundled: false, fellBack: false) == .python)
        #expect(HostSupervisor.host(chosen: .rust, rustBundled: true, fellBack: true) == .python)
    }

    /// A build with only the Rust host runs it whatever was chosen, and has
    /// no Python to fall back to.
    @Test func aBuildWithOnlyTheRustHostRunsIt() {
        for chosen in [HostImplementation.python, .rust] {
            for fellBack in [false, true] {
                #expect(HostSupervisor.host(chosen: chosen, rustBundled: true, pythonBundled: false,
                                            fellBack: fellBack) == .rust)
            }
        }
        #expect(HostSupervisor.host(chosen: .rust, rustBundled: false, pythonBundled: true, fellBack: false) == .python)
    }

    /// Picking Rust again after the fallback retries it; picking the same
    /// host otherwise changes nothing (#327).
    @Test func pickingAHostAfterOneFailedToStartStartsIt() {
        // The Rust host could not be launched: no process, so picking Python
        // must start it rather than wait for one to replace.
        #expect(HostSupervisor.startsPickedHost(state: .failed("not executable"), running: false))
        #expect(!HostSupervisor.startsPickedHost(state: .failed("not executable"), running: true))
        #expect(!HostSupervisor.startsPickedHost(state: .starting, running: false))
        #expect(!HostSupervisor.startsPickedHost(state: .external, running: false))
        #expect(!HostSupervisor.startsPickedHost(state: .running, running: true))
        #expect(!HostSupervisor.startsPickedHost(state: nil, running: false))
    }

    @Test func pickingRustAgainAfterTheFallbackRetriesIt() {
        #expect(HostSupervisor.appliesChoice(.rust, was: .rust, fellBack: true))
        #expect(!HostSupervisor.appliesChoice(.rust, was: .rust, fellBack: false))
        #expect(!HostSupervisor.appliesChoice(.python, was: .python, fellBack: true))
        #expect(HostSupervisor.appliesChoice(.python, was: .rust, fellBack: false))
        #expect(HostSupervisor.appliesChoice(.rust, was: .python, fellBack: false))
    }

    /// Rust is the default (#318); a user who picked Python keeps it.
    @Test func rustIsTheDefaultHost() {
        let saved = UserDefaults.standard.string(forKey: HostImplementation.defaultsKey)
        defer { UserDefaults.standard.set(saved, forKey: HostImplementation.defaultsKey) }
        UserDefaults.standard.removeObject(forKey: HostImplementation.defaultsKey)
        #expect(HostImplementation.chosen == .rust)
        UserDefaults.standard.set("python", forKey: HostImplementation.defaultsKey)
        #expect(HostImplementation.chosen == .python)
        UserDefaults.standard.set("go", forKey: HostImplementation.defaultsKey)
        #expect(HostImplementation.chosen == .rust)
    }

    /// Only this app's own Rust host counts as a leftover, never another copy's.
    @Test func onlyThisAppsRustHostIsTakenForALeftover() {
        let python = "/Applications/OpenVoice.app/Contents/Resources/host/python/"
        let rust = "/Applications/OpenVoice.app/Contents/Resources/rust-host/openvoice-host"
        #expect(HostSupervisor.isOurs(rust, python: python, rustHost: rust))
        #expect(HostSupervisor.isOurs(python + "bin/python3.12", python: python, rustHost: rust))
        #expect(!HostSupervisor.isOurs("/Volumes/OpenVoice/OpenVoice.app/Contents/Resources/rust-host/openvoice-host",
                                       python: python, rustHost: rust))
        #expect(!HostSupervisor.isOurs(rust + "-old", python: python, rustHost: rust))
        #expect(!HostSupervisor.isOurs(rust, python: python, rustHost: nil))
        // A build with only the Rust host has no Python of its own.
        #expect(HostSupervisor.isOurs(rust, python: nil, rustHost: rust))
        #expect(!HostSupervisor.isOurs(python + "bin/python3.12", python: nil, rustHost: rust))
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

    /// Restarts wait for a typed question as they do for a session, and the end of one does not end the other.
    @MainActor @Test func aTypedQuestionHoldsBackRestarts() {
        let supervisor = HostSupervisor.shared
        #expect(!supervisor.inUse)
        supervisor.askStarted()
        #expect(supervisor.inUse && !supervisor.sessionRunning)
        supervisor.sessionStarted()
        supervisor.askEnded()
        #expect(supervisor.inUse)
        supervisor.askStarted()
        supervisor.sessionEnded()
        #expect(supervisor.inUse)
        supervisor.askEnded()
        #expect(!supervisor.inUse)
    }
}
