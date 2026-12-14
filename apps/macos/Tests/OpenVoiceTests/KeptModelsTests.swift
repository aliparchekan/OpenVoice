import Foundation
import Testing
@testable import OpenVoice

@Suite struct KeptModelsTests {
    @Test func aKeptServerAndItsEngineProcessesAreSparedTheRestStopped() {
        // 10: a kept speech server, 11 its engine process, 12 that one's child.
        // 20: a host left from before, 30: a download.
        let parents: [pid_t: pid_t] = [10: 1, 11: 10, 12: 11, 20: 1, 30: 1]
        let stop = KeptModels.leftovers(ours: [10, 11, 12, 20, 30], kept: [10], parent: { parents[$0] })
        #expect(stop == [20, 30])
        #expect(KeptModels.leftovers(ours: [10, 11, 20], kept: [], parent: { parents[$0] }) == [10, 11, 20])
    }

    @Test func onlyTheSameAppVersionsServersAreKept() throws {
        let file = FileManager.default.temporaryDirectory.appending(path: "kept-\(UUID().uuidString).json")
        defer { try? FileManager.default.removeItem(at: file) }
        try KeptModels(version: "0.1.190", servers: ["asr": 10, "llm": 40]).save(to: file)
        #expect(KeptModels.load(from: file, version: "0.1.190")?.servers == ["asr": 10, "llm": 40])
        // A newer app may run its models differently: it starts its own.
        #expect(KeptModels.load(from: file, version: "0.1.191") == nil)
        #expect(KeptModels.load(from: file.appendingPathExtension("missing"), version: "0.1.190") == nil)
    }

    @MainActor @Test func keepingModelsLoadedIsOffByDefault() {
        let defaults = UserDefaults(suiteName: "kept-\(UUID().uuidString)")!
        #expect(AppSettings.keepModelsLoaded(in: defaults) == false)
        defaults.set(true, forKey: "keepModelsLoaded")
        #expect(AppSettings.keepModelsLoaded(in: defaults) == true)
    }

    /// After a restart a kept process ID can belong to another program: it is neither ended nor adopted.
    @Test func aKeptIDThatIsNotOneOfOurPythonsIsDropped() {
        let kept: [HostSupervisor.Service: pid_t] = [.asr: 501, .llm: 502]
        #expect(HostSupervisor.stillOurs(kept, ours: [501, 900]) == [.asr: 501])
        #expect(HostSupervisor.stillOurs(kept, ours: []).isEmpty)
    }
}
