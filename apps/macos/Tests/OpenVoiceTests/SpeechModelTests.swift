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

/// Tina's report: with Fast chosen the app also ran the accurate model, and with Accurate the fast one, so two speech
/// models sat in memory beside the text model. One runs now, for the chosen speed.
@Suite struct OneSpeechModelTests {
    @Test func fastRunsAloneOnlyWhenChosenAndAvailable() {
        #expect(HostSupervisor.fastOnly(speech: .qwen, speed: .fast, runtime: .mlx, installed: false))
        #expect(HostSupervisor.fastOnly(speech: .qwen, speed: .fast, runtime: .vllm, installed: true))
        #expect(!HostSupervisor.fastOnly(speech: .qwen, speed: .fast, runtime: .vllm, installed: false))
        #expect(!HostSupervisor.fastOnly(speech: .qwen, speed: .accurate, runtime: .mlx, installed: true))
        #expect(!HostSupervisor.fastOnly(speech: .cohere, speed: .fast, runtime: .mlx, installed: true))
    }

    @Test func withAccurateTheHostIsToldThereIsNoFastModel() {
        let env = HostSupervisor.hostEnvironment(speech: .qwen, fastOnly: false, endpoints: [:])
        #expect(env == ["OPENVOICE_ASR_FAST_URL": "none"])
    }

    @Test func withFastBothSpeechRoutesGoToTheFastModel() {
        let env = HostSupervisor.hostEnvironment(speech: .qwen, fastOnly: true, endpoints: [:])
        #expect(env["OPENVOICE_ASR_URL"] == "http://127.0.0.1:8103")
        #expect(env["OPENVOICE_ASR_MODEL"] == HostSupervisor.fastName)
        #expect(env["OPENVOICE_ASR_FAST_URL"] == nil)  // the host's default, 8103
    }

    @Test func speechSentElsewhereStillWins() {
        let elsewhere = ["OPENVOICE_ASR_URL": "http://127.0.0.1:9000", "OPENVOICE_ASR_MODEL": "mine"]
        let env = HostSupervisor.hostEnvironment(speech: .qwen, fastOnly: true, endpoints: elsewhere)
        #expect(env["OPENVOICE_ASR_URL"] == "http://127.0.0.1:9000" && env["OPENVOICE_ASR_MODEL"] == "mine")
    }
}

/// The paths Xiaopeng found on #321 where no speech server was left to answer.
@MainActor @Suite struct OneSpeechServerTests {
    @Test func aFinishedInstallStartsTheFastModel() {
        #expect(HostSupervisor.installEnded(0) == .off)
        #expect(HostSupervisor.needsStart(HostSupervisor.installEnded(0), hasProcess: false))
        #expect(!HostSupervisor.needsStart(.installing, hasProcess: false))
        #expect(HostSupervisor.installEnded(1) != .off)
    }

    @Test func dictationWaitsForTheServerThatAnswers() {
        let needed = HostSupervisor.needed(for: .transcribe, fast: false, fastOnly: true)
        #expect(needed == [.asrFast])
        #expect(HostSupervisor.wait(for: needed, in: [.asr: .off, .asrFast: .starting]) == .loading(.asrFast))
        #expect(HostSupervisor.needed(for: .transcribe, fast: false) == [.asr])
    }

    @Test func noSessionStartsWhileTheSpeedSwitches() {
        #expect(HostSupervisor.wait(for: [.asr], in: [.asr: .running], switching: true) == .loading(.asr))
        #expect(HostSupervisor.wait(for: [.llm], in: [.llm: .running], switching: true) == nil)
        #expect(HostSupervisor.wait(for: [.asr], in: [.asr: .running]) == nil)
    }
}
