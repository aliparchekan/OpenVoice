import Foundation

/// What holds the talks (Model tab, while Talk with Agent aloud is on): the
/// app's three models, or one live model that hears and speaks by itself.
/// The app doesn't download or start a live model: the user runs its server
/// on this Mac, and the host connects to it (docs/subsystems/full-duplex.md).
enum TalkModel: String, CaseIterable, Identifiable {
    case builtIn
    case amphion
    case miniCPM
    case llada

    var id: String { rawValue }

    @MainActor var name: String {
        switch self {
        case .builtIn: tr("Speech, text and voice models (built in)", "语音、文本和声音模型（内置）")
        case .amphion: "AmphionLive 1.0"
        case .miniCPM: "MiniCPM-o 5.5"
        case .llada: "LLaDA3.0-Live"
        }
    }

    /// The program that serves it, and the memory it took on a Mac Studio.
    @MainActor var server: String {
        switch self {
        case .builtIn: ""
        case .amphion: tr("the AmphionLive server", "AmphionLive 服务器")
        case .miniCPM: tr("llama.cpp-omni (about 25 GB of memory in 4-bit, 75 GB at full size)",
                          "llama.cpp-omni（4 位约需 25 GB 内存，完整版约 75 GB）")
        case .llada: tr("llada3-live-mlx (up to about 32 GB of memory in 8-bit, 41 GB at full size)",
                        "llada3-live-mlx（8 位最多约 32 GB 内存，完整版约 41 GB）")
        }
    }

    /// Where its server usually is.
    var address: String {
        switch self {
        case .builtIn: ""
        case .amphion: "ws://127.0.0.1:8080/ws/amphionlive"
        case .miniCPM: "ws://127.0.0.1:19095/backend"
        case .llada: "http://127.0.0.1:18880"
        }
    }

    /// `address` as the host takes it for this model, or nil: the host tells
    /// the models apart by it, and with one it can't use it would not start.
    func checked(_ address: String) -> String? {
        let address = address.trimmingCharacters(in: .whitespacesAndNewlines)
        guard self != .builtIn, let given = URLComponents(string: address), let usual = URLComponents(string: self.address),
              given.scheme == usual.scheme, given.host == "127.0.0.1", let port = given.port, (1...65535).contains(port),
              given.path == usual.path || (usual.path.isEmpty && given.path == "/"),
              given.query == nil, given.fragment == nil, given.user == nil, given.password == nil else { return nil }
        return address
    }

    /// What the host needs to hand the talks to it.
    func hostEnvironment(_ address: String) -> [String: String] {
        checked(address).map { ["OPENVOICE_LABS": "1", "OPENVOICE_LIVE_URL": $0] } ?? [:]
    }

    /// Whether a server is there: any answer will do, they have no route in common.
    static func answers(_ address: String) async -> Bool {
        guard var url = URLComponents(string: address) else { return false }
        (url.scheme, url.path) = ("http", "/health")
        guard let url = url.url else { return false }
        return (try? await URLSession.shared.data(for: URLRequest(url: url, timeoutInterval: 1))) != nil
    }
}
