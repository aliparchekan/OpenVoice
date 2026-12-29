import Foundation

/// What the host reports about its models (`/v1/health`): whether each
/// answers, and which it is. Read at launch, after each session, when the
/// Model tab opens and once the built-in host answers.
@MainActor
final class HostStatus: ObservableObject {
    static let shared = HostStatus()

    /// Counts refreshes, so an older one that ends last can't overwrite a
    /// newer one's result.
    private var generation = 0

    private init() {}

    struct Backend: Decodable, Sendable {
        let ok: Bool
        let model: String?
        /// Whether it runs on this Mac, and its server's host name; older hosts send neither.
        let local: Bool?
        let host: String?
    }

    /// `backends`: asr, asr_fast and mt (when the host has them), llm.
    struct Health: Decodable, Sendable {
        let status: String
        let backends: [String: Backend]
    }

    @Published private(set) var health: Health?
    /// Why the host couldn't be read, if it couldn't.
    @Published private(set) var error: String?

    /// Whether the host has a fast speech model, answering or not.
    var fastConfigured: Bool { health?.backends["asr_fast"] != nil }
    /// Whether the fast speech model answers: only then is `fast` sent,
    /// since a stopped one would fail every sentence.
    var fastAvailable: Bool { Self.fastAnswers(health) }

    nonisolated static func fastAnswers(_ health: Health?) -> Bool { health?.backends["asr_fast"]?.ok == true }

    /// Labs: whether the host can talk (`capabilities.listen.talk`): the Rust host, with a voice.
    @Published private(set) var offersTalk = false

    nonisolated static func offersTalk(_ capabilities: Data) -> Bool {
        let object = try? JSONSerialization.jsonObject(with: capabilities) as? [String: Any]
        return (object?["listen"] as? [String: Any])?["talk"] as? Bool == true
    }

    /// Labs: whether the host offers computer use (`capabilities.computer.enabled`). Only then is `computer`
    /// sent: a host that doesn't know the option rejects the whole request.
    @Published private(set) var offersComputerUse = false

    nonisolated static func offersComputerUse(_ capabilities: Data) -> Bool {
        let object = try? JSONSerialization.jsonObject(with: capabilities) as? [String: Any]
        return (object?["computer"] as? [String: Any])?["enabled"] as? Bool == true
    }

    func refresh() async {
        generation += 1
        let id = generation
        do {
            let url = HostAddress.httpURL(AppSettings.hostURL).appending(path: "v1/health")
            let (data, response) = try await URLSession.shared.data(from: url)
            if let http = response as? HTTPURLResponse, http.statusCode != 200 {
                throw URLError(.badServerResponse)
            }
            let health = try JSONDecoder().decode(Health.self, from: data)
            let capabilities = try? await URLSession.shared.data(
                from: HostAddress.httpURL(AppSettings.hostURL).appending(path: "v1/capabilities")).0
            guard id == generation else { return }
            self.health = health
            offersTalk = capabilities.map(Self.offersTalk) ?? false
            offersComputerUse = capabilities.map(Self.offersComputerUse) ?? false
            error = nil
        } catch {
            guard id == generation else { return }
            health = nil
            offersTalk = false
            offersComputerUse = false
            self.error = error.localizedDescription
        }
    }
}
