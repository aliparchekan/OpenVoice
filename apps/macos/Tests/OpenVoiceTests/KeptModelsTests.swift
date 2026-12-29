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
        // How the kept text model was started survives the quit; a file from before says nothing (#384 review).
        #expect(KeptModels.load(from: file, version: "0.1.190")?.computerUse == nil)
        try KeptModels(version: "0.1.190", servers: ["llm": 40], computerUse: true).save(to: file)
        #expect(KeptModels.load(from: file, version: "0.1.190")?.computerUse == true)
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

    /// Removing a model whose servers were kept from the last quit and adopted at launch stops them all
    /// (on MLX, Qwen3-ASR's accurate and fast servers, #248), after taking them off the books so the
    /// 2 s watcher doesn't start them again. Real processes stand in for the two servers.
    @MainActor @Test func removingAModelStopsItsKeptServersAndNothingRestartsThem() async throws {
        let workers = try [0, 1].map { _ in
            let p = Process()
            p.executableURL = URL(filePath: "/bin/sleep")
            p.arguments = ["60"]
            try p.run()
            return p
        }
        defer { workers.forEach { if $0.isRunning { $0.terminate() } } }
        var processes: [HostSupervisor.Service: Process] = [:]
        var adopted: [HostSupervisor.Service: pid_t] = [.asr: workers[0].processIdentifier,
                                                         .asrFast: workers[1].processIdentifier, .llm: 99]
        let (children, kept) = HostSupervisor.takeOut([.asr, .asrFast], processes: &processes, adopted: &adopted)
        #expect(children.isEmpty)
        #expect(Set(kept) == Set(workers.map(\.processIdentifier)))
        #expect(adopted == [.llm: 99])  // the watcher stops when its server is no longer adopted
        for pid in kept { await HostSupervisor.end(pid) }
        for _ in 0..<20 where workers.contains(where: \.isRunning) { try await Task.sleep(for: .milliseconds(50)) }
        #expect(workers.allSatisfy { !$0.isRunning })
    }

    /// While kept servers are still being probed and adopted at launch, Qwen can't be removed: its files
    /// would go from under a server the app is about to adopt (#219 review).
    @Test func aModelCantBeRemovedWhileItsServersAreStillStarting() {
        let mlx = HostSupervisor.servers(from: .asr, speech: .qwen, runtime: .mlx)
        #expect(!HostSupervisor.canRemove(servers: mlx, states: [.asr: .starting, .asrFast: .starting], installing: false))
        #expect(!HostSupervisor.canRemove(servers: mlx, states: [.asr: .running, .asrFast: .starting], installing: false))
        #expect(HostSupervisor.canRemove(servers: mlx, states: [.asr: .running, .asrFast: .running], installing: false))
    }
}
