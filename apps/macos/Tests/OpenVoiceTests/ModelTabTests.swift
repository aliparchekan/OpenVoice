import Foundation
import Testing
@testable import OpenVoice

struct ModelTabTests {
    @Test func everyDownloadedModelIsListedChosenOrNot() throws {
        let hub = FileManager.default.temporaryDirectory.appending(path: UUID().uuidString)
        defer { try? FileManager.default.removeItem(at: hub) }
        for repo in ["models--Qwen--Qwen3-ASR-1.7B", "models--mlx-community--cohere-transcribe-2.0-nano-8bit"] {
            try FileManager.default.createDirectory(at: hub.appending(path: repo), withIntermediateDirectories: true)
        }
        let listed = HostSupervisor.downloadedModels(hub: hub, fast: hub.appending(path: "no-fast-model"), chosen: .cohereNano)
        #expect(listed.map(\.name) == ["Qwen3-ASR 1.7B", "Cohere Transcribe 2 Nano"])
        // Only the chosen one has a server to stop before it is deleted.
        #expect(listed.map(\.service) == [nil, .asr])
    }

    /// On MLX the fast model runs from Qwen3-ASR's own files (#248): it starts when they finish downloading,
    /// and stops when they are removed.
    @Test func onMLXQwensDownloadStartsAndItsRemovalStopsTheFastModelToo() {
        #expect(HostSupervisor.servers(from: .asr, speech: .qwen, runtime: .mlx) == [.asr, .asrFast])
        #expect(HostSupervisor.servers(from: .asr, speech: .qwen, runtime: .vllm) == [.asr])
        #expect(HostSupervisor.servers(from: .asr, speech: .cohere, runtime: .mlx) == [.asr])
        #expect(HostSupervisor.servers(from: .llm, speech: .qwen, runtime: .mlx) == [.llm])
    }

    /// The fast model built for vLLM is unused on MLX: removing it mustn't stop the MLX fast server.
    @Test func onMLXTheFastModelBuiltForVLLMIsOnlySpaceToFree() throws {
        let hub = FileManager.default.temporaryDirectory.appending(path: UUID().uuidString)
        defer { try? FileManager.default.removeItem(at: hub) }
        let fast = hub.appending(path: "qwen3-asr-1.7b-q4")
        try FileManager.default.createDirectory(at: fast, withIntermediateDirectories: true)
        let onMLX = HostSupervisor.downloadedModels(hub: hub, fast: fast, chosen: .qwen, runtime: .mlx)
        let onVLLM = HostSupervisor.downloadedModels(hub: hub, fast: fast, chosen: .qwen, runtime: .vllm)
        #expect(onMLX.map(\.service) == [nil])
        #expect(onVLLM.map(\.service) == [.asrFast])
    }

    /// Newer Hugging Face caches keep the weights in one store beside the model folders, which only link to them.
    @Test func aModelInTheSharedStoreIsMeasuredAndRemovedWholeButSharedFilesStay() throws {
        let hub = FileManager.default.temporaryDirectory.appending(path: UUID().uuidString)
        defer { try? FileManager.default.removeItem(at: hub) }
        let files = FileManager.default
        for dir in ["blobs/aa", "blobs/bb", "models--a--x/blobs", "models--b--y/blobs"] {
            try files.createDirectory(at: hub.appending(path: dir), withIntermediateDirectories: true)
        }
        try Data(count: 1 << 20).write(to: hub.appending(path: "blobs/aa/weights"))
        try Data(count: 1 << 16).write(to: hub.appending(path: "blobs/bb/tokenizer"))
        try files.createSymbolicLink(atPath: hub.appending(path: "models--a--x/blobs/w").path, withDestinationPath: "../../blobs/aa/weights")
        try files.createSymbolicLink(atPath: hub.appending(path: "models--a--x/blobs/t").path, withDestinationPath: "../../blobs/bb/tokenizer")
        try files.createSymbolicLink(atPath: hub.appending(path: "models--b--y/blobs/t").path, withDestinationPath: "../../blobs/bb/tokenizer")
        let model = hub.appending(path: "models--a--x")
        #expect(HostSupervisor.size(of: model) >= (1 << 20) + (1 << 16))

        let (freed, removed) = HostSupervisor.delete(model)
        #expect(removed && freed >= 1 << 20)
        #expect(!files.fileExists(atPath: model.path))
        #expect(!files.fileExists(atPath: hub.appending(path: "blobs/aa/weights").path))
        // Another model still links to the tokenizer.
        #expect(files.fileExists(atPath: hub.appending(path: "blobs/bb/tokenizer").path))
    }

    @Test func aLocalServersModelsAreReadFromItsModelList() {
        let ollama = Data(#"{"object":"list","data":[{"id":"qwen3:8b","object":"model"},{"id":"llama3.2:latest","object":"model"}]}"#.utf8)
        #expect(LocalServers.ids(ollama) == ["qwen3:8b", "llama3.2:latest"])
        #expect(LocalServers.ids(Data("not json".utf8)).isEmpty)
        #expect(LocalServers.name(of: "http://127.0.0.1:11434") == "Ollama")
        #expect(LocalServers.name(of: "https://api.example.com") == nil)
    }
}
