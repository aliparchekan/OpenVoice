import Foundation
import Testing
@testable import OpenVoice

struct SpeechModelTests {
    @Test func qwenNeedsNothingNewAndCohereTurnsTheFastModelOff() {
        #expect(SpeechModel.qwen.hostEnvironment.isEmpty)
        #expect(SpeechModel.cohereNano.hostEnvironment == ["OPENVOICE_ASR_MODEL": "cohere-transcribe-2.0-nano",
                                                          "OPENVOICE_ASR_FAST_URL": "none"])
        #expect(Set(SpeechModel.allCases.map(\.served)).count == SpeechModel.allCases.count)
    }

    @Test func speechSentToAnotherServerWinsOverTheLocalChoice() {
        let elsewhere = ["OPENVOICE_ASR_URL": "https://asr.example.com", "OPENVOICE_ASR_MODEL": "whisper",
                         "OPENVOICE_ASR_FAST_URL": "none"]
        let env = HostSupervisor.hostEnvironment(speech: .cohere, endpoints: elsewhere)
        #expect(env["OPENVOICE_ASR_MODEL"] == "whisper" && env["OPENVOICE_ASR_URL"] == "https://asr.example.com")
        #expect(HostSupervisor.hostEnvironment(speech: .cohere, endpoints: [:])["OPENVOICE_ASR_MODEL"] == "cohere-transcribe-2.0")
    }

    @Test func speechRunsOnMLXUnlessTheUserChoosesVLLMForQwen() {
        let cohere = HostSupervisor.speechArguments(.cohereNano, snapshot: "/cache/nano", host: "/app/host", runtime: .vllm)
        #expect(cohere == ["-s", "/app/host/src/host/workers/mlx_asr.py", "/cache/nano",
                           "--name", "cohere-transcribe-2.0-nano", "--port", "8100"])
        let qwen = HostSupervisor.speechArguments(.qwen, snapshot: "/cache/qwen", host: "/app/host", runtime: .mlx)
        #expect(qwen == ["-s", "/app/host/src/host/workers/mlx_asr.py", "/cache/qwen",
                         "--name", "Qwen/Qwen3-ASR-1.7B", "--port", "8100"])
        let vllm = HostSupervisor.speechArguments(.qwen, snapshot: "/cache/qwen", host: "/app/host", runtime: .vllm)
        #expect(vllm == ["-s", "-m", "vllm.entrypoints.cli.main", "serve", "Qwen/Qwen3-ASR-1.7B",
                         "--host", "127.0.0.1", "--port", "8100"])
        // The fast model: the same files, quantized on load, under the name the host asks for.
        #expect(HostSupervisor.fastSpeechArguments(snapshot: "/cache/qwen", host: "/app/host")
                == ["-s", "/app/host/src/host/workers/mlx_asr.py", "/cache/qwen", "--name", "Qwen3-ASR-1.7B-4bit",
                    "--bits", "4", "--port", "8103"])
    }

    @Test func mlxIsTheDefault() {
        let saved = UserDefaults.standard.string(forKey: SpeechRuntime.defaultsKey)
        defer { UserDefaults.standard.set(saved, forKey: SpeechRuntime.defaultsKey) }
        UserDefaults.standard.removeObject(forKey: SpeechRuntime.defaultsKey)
        #expect(SpeechRuntime.chosen == .mlx)
        UserDefaults.standard.set("vllm", forKey: SpeechRuntime.defaultsKey)
        #expect(SpeechRuntime.chosen == .vllm)
    }
}
