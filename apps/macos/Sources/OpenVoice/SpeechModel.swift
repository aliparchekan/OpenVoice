import Foundation

/// The speech models the Model tab offers for port 8100. They run on
/// `host/workers/mlx_asr.py` (mlx-audio, in the bundled runtime); Qwen3-ASR can
/// run on vLLM instead (SpeechRuntime). How each did: README.md, "Choosing a speech model".
enum SpeechModel: String, CaseIterable, Identifiable {
    case qwen
    case cohere
    case cohereNano

    var id: String { rawValue }

    /// Its Hugging Face repository, downloaded into the cache.
    var repo: String {
        switch self {
        case .qwen: "Qwen/Qwen3-ASR-1.7B"
        case .cohere: "nativ-community/cohere-transcribe-2.0-8bit"
        case .cohereNano: "mlx-community/cohere-transcribe-2.0-nano-8bit"
        }
    }

    /// The model id its server answers to (`OPENVOICE_ASR_MODEL`).
    var served: String {
        switch self {
        case .qwen: repo
        case .cohere: "cohere-transcribe-2.0"
        case .cohereNano: "cohere-transcribe-2.0-nano"
        }
    }

    var name: String {
        switch self {
        case .qwen: "Qwen3-ASR 1.7B"
        case .cohere: "Cohere Transcribe 2"
        case .cohereNano: "Cohere Transcribe 2 Nano"
        }
    }

    var download: String {
        switch self {
        case .qwen: "4.7 GB"
        case .cohere: "2.6 GB"
        case .cohereNano: "0.57 GB"
        }
    }

    var isCohere: Bool { self != .qwen }

    /// What the host needs to use it: a Cohere model has its own name and no
    /// fast model beside it (it is faster than that one already).
    var hostEnvironment: [String: String] {
        isCohere ? ["OPENVOICE_ASR_MODEL": served, "OPENVOICE_ASR_FAST_URL": "none"] : [:]
    }

    static let defaultsKey = "speechModel"

    /// The user's choice; readable off the main actor, where the supervisor
    /// works out how to start a server.
    nonisolated static var chosen: SpeechModel {
        SpeechModel(rawValue: UserDefaults.standard.string(forKey: defaultsKey) ?? "") ?? .qwen
    }
}

/// What runs Qwen3-ASR and its fast model (Model tab). mlx-audio is ready in
/// about 3 s, against 16–35 s for vLLM, which imports itself and torch twice
/// (#212); its fast model is the same files with the decoder quantized to 4
/// bits on load, so nothing is installed. The Cohere models always use mlx-audio.
enum SpeechRuntime: String, CaseIterable, Identifiable {
    case mlx
    case vllm

    var id: String { rawValue }
    var name: String { self == .mlx ? "MLX (mlx-audio)" : "vLLM" }

    static let defaultsKey = "speechRuntime"

    nonisolated static var chosen: SpeechRuntime {
        SpeechRuntime(rawValue: UserDefaults.standard.string(forKey: defaultsKey) ?? "") ?? .mlx
    }
}

/// Which host the app runs on its port (#318): the Rust host, the default,
/// or the Python host, which the user can pick and which takes over when
/// the Rust host keeps stopping or the build has none. An unset or unknown
/// choice is the default; a saved "python" stays Python.
enum HostImplementation: String, CaseIterable, Identifiable {
    case python
    case rust

    var id: String { rawValue }

    static let defaultsKey = "hostImplementation"

    nonisolated static var chosen: HostImplementation {
        HostImplementation(rawValue: UserDefaults.standard.string(forKey: defaultsKey) ?? "") ?? .rust
    }
}
