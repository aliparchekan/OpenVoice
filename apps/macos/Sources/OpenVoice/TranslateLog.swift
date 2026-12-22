import AppKit
import SwiftUI

/// One sentence in the Translate window: what was heard and its translation.
struct TranslatedSentence: Identifiable {
    let id = UUID()
    let date = Date()
    var source: String
    /// Nil when the host heard it but couldn't translate it.
    var translation: String?
    /// The target language it was translated into.
    let language: String
    var retranslating = false
    /// What the last retranslation did.
    var note: String?
}

/// The Translate window's sentences, for this run of the app: each source
/// next to its translation (README, "Source and translation sit side by
/// side"). Editing a source sends it to `POST /v1/translate` again; the new
/// translation is copied, since the old one is already pasted.
@MainActor
final class TranslateLog: ObservableObject {
    static let shared = TranslateLog()
    /// shortcut: the latest 200 are kept; enough for a run of the app.
    private static let maxSentences = 200

    @Published private(set) var sentences: [TranslatedSentence] = []
    /// A Translate session is running: a source can't be edited then, or
    /// the next sentence would be pasted into the edit.
    @Published private(set) var isListening = false

    private var window: NSWindow?

    /// The Translate window, if it's open — for OnboardingView's focus-guarding.
    var visibleWindow: NSWindow? { window?.isVisible == true ? window : nil }

    private init() {}

    /// Opens the window on the first Translate session of a run; once the
    /// user closes it, it stays closed until they open it from the menu.
    func sessionDidStart() {
        if window == nil { show() }
        isListening = true
    }

    /// The Translate window has focus: a session started now would paste
    /// into it, not into the user's app.
    var windowIsKey: Bool { window?.isKeyWindow == true }

    func sessionDidEnd() { isListening = false }

    func add(source: String, translation: String?, language: String) {
        sentences.append(TranslatedSentence(source: source, translation: translation, language: language))
        sentences = Array(sentences.suffix(Self.maxSentences))
    }

    func clear() { sentences = [] }

    /// Translates an edited source again; the new translation is copied and
    /// saved to History.
    func retranslate(_ id: UUID, source: String) async {
        let source = source.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !isListening, !source.isEmpty, let index = sentences.firstIndex(where: { $0.id == id }),
              !sentences[index].retranslating else { return }
        sentences[index].retranslating = true
        let language = sentences[index].language
        let result = await Self.translate(source, into: language)
        guard let index = sentences.firstIndex(where: { $0.id == id }) else { return }
        sentences[index].retranslating = false
        switch result {
        case .success(let translation):
            sentences[index].source = source
            sentences[index].translation = translation
            sentences[index].note = tr("Retranslated and copied.", "已重新翻译并复制。")
            NSPasteboard.general.clearContents()
            NSPasteboard.general.setString(translation, forType: .string)
            History.shared.add(source, mode: .translate, translation: translation)
        case .failure(let error):
            sentences[index].note = tr("Couldn't retranslate: ", "无法重新翻译：") + error.message
        }
    }

    struct Failure: Error { let message: String }

    private static func translate(_ text: String, into language: String) async -> Result<String, Failure> {
        // Text goes only to an OpenVoice host, never to another program on its port.
        guard HostSupervisor.shared.hostIsUsable else {
            return .failure(Failure(message: tr("the host isn't running.", "主机没有运行。")))
        }
        if StageEndpoints.shared.endpoints[.mt] == nil {
            HostSupervisor.shared.requestTextModel()
            if let wait = HostSupervisor.wait(for: [.llm], in: HostSupervisor.shared.states) {
                return .failure(Failure(message: DictationController.describe(wait)))
            }
        }
        var request = URLRequest(url: HostAddress.httpURL(AppSettings.hostURL).appendingPathComponent("v1/translate"),
                                 timeoutInterval: 60)
        request.httpMethod = "POST"
        request.setValue("application/json", forHTTPHeaderField: "Content-Type")
        request.httpBody = body(text: text, language: language, dictionary: Vocabulary.shared.words)
        do {
            let (data, _) = try await URLSession.shared.data(for: request)
            return result(of: data)
        } catch {
            return .failure(Failure(message: error.localizedDescription))
        }
    }

    /// The `/v1/translate` request: the text, the target language and the
    /// vocabulary, as the listen session sends it.
    nonisolated static func body(text: String, language: String, dictionary: [String]) -> Data {
        var object: [String: Any] = ["text": String(text.unicodeScalars.prefix(8000)), "output_language": language]
        if !dictionary.isEmpty { object["dictionary"] = dictionary.prefix(500).map { ["term": $0] } }
        return (try? JSONSerialization.data(withJSONObject: object)) ?? Data()
    }

    /// The translation in a `/v1/translate` response, or the host's error.
    nonisolated static func result(of data: Data) -> Result<String, Failure> {
        let object = (try? JSONSerialization.jsonObject(with: data)) as? [String: Any] ?? [:]
        if let error = object["error"] as? [String: Any] {
            return .failure(Failure(message: error["message"] as? String ?? "The host reported an error."))
        }
        let text = (object["text"] as? String ?? "").trimmingCharacters(in: .whitespacesAndNewlines)
        return text.isEmpty ? .failure(Failure(message: "The host sent no translation.")) : .success(text)
    }

    /// A floating window at the right of the screen, shown without taking
    /// focus, so each translation still pastes where the user is typing.
    func show() {
        if window == nil {
            let window = NSWindow(contentRect: NSRect(x: 0, y: 0, width: 520, height: 360),
                                  styleMask: [.titled, .closable, .resizable, .miniaturizable],
                                  backing: .buffered, defer: false)
            window.title = "OpenVoice — " + DictationMode.translate.label
            window.contentView = NSHostingView(rootView: TranslateView(log: self))
            window.level = .floating
            window.isReleasedWhenClosed = false
            window.collectionBehavior = [.canJoinAllSpaces, .fullScreenAuxiliary]
            if let frame = NSScreen.main?.visibleFrame {
                window.setFrameOrigin(NSPoint(x: frame.maxX - 560, y: frame.minY + 80))
            }
            self.window = window
        }
        window?.orderFrontRegardless()
    }
}
