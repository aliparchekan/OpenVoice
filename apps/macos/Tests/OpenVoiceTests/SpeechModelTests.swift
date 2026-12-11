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

    @Test func aCohereModelRunsOnTheWorkerAndQwenOnVLLM() {
        let cohere = HostSupervisor.speechArguments(.cohereNano, snapshot: "/cache/nano", host: "/app/host")
        #expect(cohere == ["-s", "/app/host/src/host/workers/cohere_asr.py", "/cache/nano",
                           "--name", "cohere-transcribe-2.0-nano", "--port", "8100"])
        let qwen = HostSupervisor.speechArguments(.qwen, snapshot: "/cache/qwen", host: "/app/host")
        #expect(qwen == ["-s", "-m", "vllm.entrypoints.cli.main", "serve", "Qwen/Qwen3-ASR-1.7B",
                         "--host", "127.0.0.1", "--port", "8100"])
    }
}
