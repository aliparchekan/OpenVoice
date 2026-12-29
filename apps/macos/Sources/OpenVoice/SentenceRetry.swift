import AppKit
import Foundation

/// A failed sentence's audio (WAV) and the session's options, as JSON: what
/// `POST /v1/dictate` needs to try it again.
struct SentenceAudio: Sendable, Equatable {
    let wav: Data
    let options: Data
}

/// A sentence that failed in Transcribe or Translate and failed again when
/// retried at once. Kept in memory with its audio, never on disk, until it is
/// retried or discarded or the app quits.
struct FailedSentence: Identifiable {
    let id = UUID()
    let date: Date
    let mode: DictationMode
    let audio: SentenceAudio
    var message: String
    var retrying = false
}

/// Retries failed sentences through `POST /v1/dictate`. A recovered sentence
/// is copied and saved to History, never pasted: by then the cursor may be
/// somewhere else.
@MainActor
final class FailedSentences: ObservableObject {
    static let shared = FailedSentences()
    /// shortcut: at most 20 are kept (the oldest goes first); each is a few seconds of audio.
    private static let maxItems = 20

    @Published private(set) var items: [FailedSentence] = []

    enum Outcome: Equatable {
        /// Copied and saved to History.
        case recovered(String)
        /// The host heard nothing to keep in it.
        case empty
        case failed(String)
    }

    /// Right after the sentence failed: one more try, once the host says the
    /// speech model answers (usually what failed: it was restarting, say), or
    /// after `readySeconds` if it doesn't. If that fails too, it is kept for
    /// Retry in the History tab.
    func retryOnce(_ audio: SentenceAudio, mode: DictationMode) async -> Outcome {
        // shortcut: checks only the accurate speech model; a fast-speed sentence also needs the fast one.
        _ = await Self.waitUntil(seconds: Self.readySeconds, every: .seconds(1)) {
            await HostStatus.shared.refresh()
            return HostStatus.shared.health?.backends["asr"]?.ok == true
        }
        let outcome = await Self.dictate(audio, mode: mode)
        if case .failed(let message) = outcome {
            items.insert(FailedSentence(date: .now, mode: mode, audio: audio, message: message), at: 0)
            items = Array(items.prefix(Self.maxItems))
        }
        return outcome
    }

    private static let readySeconds = 10.0

    /// Asks `ready` every `every` until it says yes (true) or `seconds` pass (false).
    static func waitUntil(seconds: Double, every: Duration, _ ready: () async -> Bool) async -> Bool {
        let deadline = Date.now.addingTimeInterval(seconds)
        while true {
            if await ready() { return true }
            if Date.now >= deadline { return false }
            try? await Task.sleep(for: every)
        }
    }

    func retry(_ id: UUID) async {
        guard let index = items.firstIndex(where: { $0.id == id }), !items[index].retrying else { return }
        items[index].retrying = true
        let item = items[index]
        let outcome = await Self.dictate(item.audio, mode: item.mode)
        guard let index = items.firstIndex(where: { $0.id == id }) else { return }
        if case .failed(let message) = outcome {
            items[index].message = message
            items[index].retrying = false
        } else {
            items.remove(at: index)
        }
    }

    func discard(_ id: UUID) {
        items.removeAll { $0.id == id }
    }

    /// Sends the sentence; a result is copied and saved to History.
    private static func dictate(_ audio: SentenceAudio, mode: DictationMode) async -> Outcome {
        // Audio goes only to an OpenVoice host, never to another program on its port.
        guard HostSupervisor.shared.hostIsUsable else {
            return .failed(tr("The host isn't running.", "主机没有运行。"))
        }
        let boundary = "OpenVoice-\(UUID().uuidString)"
        var request = URLRequest(url: HostAddress.httpURL(AppSettings.hostURL).appendingPathComponent("v1/dictate"),
                                 timeoutInterval: 120)
        request.httpMethod = "POST"
        request.setValue("multipart/form-data; boundary=\(boundary)", forHTTPHeaderField: "Content-Type")
        request.httpBody = multipart(audio, boundary: boundary)
        let object: [String: Any]
        do {
            let (data, _) = try await URLSession.shared.data(for: request)
            object = try JSONSerialization.jsonObject(with: data) as? [String: Any] ?? [:]
        } catch {
            return .failed(error.localizedDescription)
        }
        if let error = object["error"] as? [String: Any] {
            return .failed(error["message"] as? String ?? tr("The host reported an error.", "主机报告了错误。"))
        }
        let text = (object["text"] as? String ?? "").trimmingCharacters(in: .whitespacesAndNewlines)
        let raw = (object["raw"] as? String ?? "").trimmingCharacters(in: .whitespacesAndNewlines)
        // The host then sends the untranslated sentence, which isn't a translation.
        if (object["warnings"] as? [String] ?? []).contains("translate_failed") {
            return .failed(tr("Heard but not translated: ", "听到了但未翻译：") + raw)
        }
        guard !text.isEmpty else { return .empty }
        NSPasteboard.general.clearContents()
        NSPasteboard.general.setString(text, forType: .string)
        History.shared.add(mode == .translate ? raw : text, mode: mode, translation: mode == .translate ? text : nil)
        return .recovered(text)
    }

    /// The `/v1/dictate` body: the `audio` file and the `options` JSON.
    nonisolated static func multipart(_ audio: SentenceAudio, boundary: String) -> Data {
        var body = Data()
        func line(_ s: String) { body.append(Data((s + "\r\n").utf8)) }
        line("--\(boundary)")
        line("Content-Disposition: form-data; name=\"options\"")
        line("Content-Type: application/json")
        line("")
        body.append(audio.options)
        line("")
        line("--\(boundary)")
        line("Content-Disposition: form-data; name=\"audio\"; filename=\"sentence.wav\"")
        line("Content-Type: audio/wav")
        line("")
        body.append(audio.wav)
        line("")
        line("--\(boundary)--")
        return body
    }
}
