import Foundation
import Testing
@testable import OpenVoice

struct StageEndpointsTests {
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
