import Foundation
import os

/// One hands-free session on the host's `/v1/listen` WebSocket, in
/// transcribe or translate mode. The app streams microphone audio (16 kHz mono PCM16,
/// see PCMStreamer); the host finds where each sentence starts and ends,
/// sends live partial text while it is spoken and a transcript when it
/// ends. Protocol: docs/reference.md.
///
/// Events arrive on the main actor, in the order the host sent them.
/// `sendAudio` may be called from any thread.
final class HostListenSession: NSObject, URLSessionWebSocketDelegate, @unchecked Sendable {
    enum Event: Sendable {
        case ready
        case speechStart
        /// The sentence being spoken so far, first after about 0.6 s, then less often for long speech.
        case partial(String)
        case speechEnd
        /// What sounded like speech was too short or quiet to be a sentence;
        /// no transcript follows.
        case speechDropped
        /// The finished sentence: what to paste (in translate mode the
        /// translation) and what was heard; `notes`, the notes an Agent answer used.
        case transcript(String, raw: String, notes: [String], cleanUpFailed: Bool)
        /// Translate: the sentence was heard (`raw`) but not translated
        /// (`translate_failed`); the host's `text` is then the untranslated
        /// sentence, which must not be pasted as a translation.
        case translationFailed(raw: String)
        /// Summary: what was heard (`raw`) couldn't be summarized
        /// (`summarize_failed`); the host's `text` is then the transcript,
        /// which must not be pasted as a summary.
        case summaryFailed(raw: String)
        /// Agent: a piece of the answer as it is written. `transcript`
        /// then carries the whole answer.
        case answerDelta(String)
        /// Agent: an action waits for the user's OK (MCP tools, when the
        /// host has them). Answer with `confirm(id:approve:)`, or by voice.
        case confirmRequest(id: String, label: String, timeoutSeconds: Int)
        /// Agent: the user's spoken yes or no to a `confirmRequest`.
        case confirmAnswered
        /// One sentence failed; the session goes on. `retry`: its audio, to
        /// send again, when the host says trying again may help.
        case sentenceFailed(String, retry: SentenceAudio?)
        /// The session is over: the host rejected or ended it, or the
        /// connection failed. No more events follow.
        case failed(String)
        /// After `stop()`: every sentence is answered and the host closed
        /// the session. No more events follow.
        case done
    }

    // Unchecked Sendable: `session` and `task` are set once, in init, before
    // anything else can reach this object; the flags and the startup audio
    // are behind a lock; the rest is immutable. URLSession calls the delegate
    // methods and the receive handler on `queue`, one at a time.
    private struct Flags {
        var isOpen = false
        var isOver = false
        var stopRequested = false
        /// Audio captured before the handshake finished, sent after `start`.
        var pending: [Data] = []
        var pendingBytes = 0
    }
    /// At most 5 s of startup audio (16 kHz × 2 bytes) is kept; a handshake
    /// that takes longer than that has failed in practice.
    private static let maxPendingBytes = 5 * 16000 * 2
    private let flags = OSAllocatedUnfairLock(initialState: Flags())
    private let onEvent: @MainActor @Sendable (Event) -> Void
    let startMessage: String
    /// What was sent, to cut a failed sentence out of.
    private let audio = SessionAudio()
    /// The session's options, for sending a failed sentence to /v1/dictate.
    private let options: Data
    /// Each ended sentence's span (`start_ms`, `end_ms`), until its final or
    /// error. Only touched on `queue`.
    private var spans: [Int: (start: Int, end: Int)] = [:]
    private let queue: OperationQueue = {
        let queue = OperationQueue()
        queue.maxConcurrentOperationCount = 1
        queue.name = "OpenVoice.HostListenSession"
        return queue
    }()
    private var session: URLSession?
    private var task: URLSessionWebSocketTask?

    /// The host's mode for `mode`. Transcribe with clean-up is the host's
    /// `polish`: fillers, stutters and spoken self-corrections are removed,
    /// and the text model runs only for a sentence that has one, so a clean
    /// sentence is pasted as fast as without. Without clean-up it is
    /// `transcribe`, the words as recognized.
    /// An Agent question to review first (`draft`) is only written down,
    /// cleaned up like Transcribe, and not answered.
    nonisolated static func hostMode(_ mode: DictationMode, cleanUp: Bool, draft: Bool = false) -> String {
        let writesDown = mode == .transcribe || (mode == .respond && draft)
        return writesDown ? (cleanUp ? "polish" : "transcribe") : mode.rawValue
    }

    /// Connects at once; `ready` follows when the host accepted the session.
    /// `endSilenceMs`: how long a pause ends a sentence (200–2000).
    /// `dictionary`: words the speech model should expect, with their aliases
    /// (at most 500). `replacements`: the user's shortcuts (not sent in Agent).
    /// `speed`: accurate or fast. `outputLanguage`: what translate mode
    /// translates into. `history`: Agent's earlier exchanges, as
    /// `{role, content}` (at most 20), so a question can follow up on them.
    /// `cleanUp`: Transcribe asks for the host's clean-up (see hostMode).
    /// `context`: where the text goes (AppContext).
    /// `form`: Summary's paragraph or bullets. `draft`: Agent writes the
    /// question down for the user to review (see hostMode).
    init(hostBaseURL: URL, mode: DictationMode, outputLanguage: String?, endSilenceMs: Int,
         dictionary: [Vocabulary.Term], replacements: [Vocabulary.Replacement] = [], speed: String, cleanUp: Bool, history: [[String: String]] = [],
         context: [String: String] = [:], form: String? = nil, pushToTalk: Bool = false, draft: Bool = false,
         onEvent: @escaping @MainActor @Sendable (Event) -> Void) {
        self.onEvent = onEvent
        var options: [String: Any] = ["mode": Self.hostMode(mode, cleanUp: cleanUp, draft: draft), "language": "auto", "speed": speed]
        if let outputLanguage {
            options["output_language"] = outputLanguage
        }
        if !dictionary.isEmpty {
            options["dictionary"] = dictionary.map { term -> [String: Any] in
                term.aliases.isEmpty ? ["term": term.term] : ["term": term.term, "aliases": term.aliases]
            }
        }
        // The host doesn't use them in respond mode.
        if !replacements.isEmpty && mode != .respond {
            options["replacements"] = replacements.map { ["say": $0.say, "write": $0.write] }
        }
        if !history.isEmpty {
            options["history"] = history
        }
        if !context.isEmpty {
            options["context"] = context
        }
        if let form {
            options["form"] = form
        }
        // The host summarizes each utterance on its own: in Summary,
        // push-to-talk makes everything said until stop one utterance.
        let partials = ProcessInfo.processInfo.environment["OPENVOICE_PARTIALS"] != "0"
        let start: [String: Any] = [
            "type": "start",
            "audio": ["encoding": "pcm_s16le", "sample_rate": 16000, "channels": 1],
            "options": options,
            // Push-to-talk: no voice detection, so everything until stop is one utterance, pauses and all.
            "vad": pushToTalk || mode == .summarize ? ["model": "off", "partials": partials]
                                                    : ["model": "silero", "end_silence_ms": endSilenceMs, "partials": partials],
        ]
        let data = try! JSONSerialization.data(withJSONObject: start)
        startMessage = String(decoding: data, as: UTF8.self)
        self.options = try! JSONSerialization.data(withJSONObject: options)
        super.init()

        let session = URLSession(configuration: .default, delegate: self, delegateQueue: queue)
        let task = session.webSocketTask(with: HostAddress.listenURL(hostBaseURL))
        self.session = session
        self.task = task
        task.resume()
        receive()
    }

    /// Audio from before the handshake finishes is kept and sent right
    /// after `start`, so a word spoken as soon as dictation starts isn't lost.
    func sendAudio(_ data: Data) {
        flags.withLock { flags in
            guard !flags.isOver, !flags.stopRequested else { return }
            if flags.isOpen {
                task?.send(.data(data)) { _ in }  // receive() reports a failed connection
            } else {
                guard flags.pendingBytes + data.count <= Self.maxPendingBytes else { return }
                flags.pending.append(data)
                flags.pendingBytes += data.count
            }
            audio.append(data)  // keep the retry buffer in the same order as the WebSocket
        }
    }

    /// A quick release can beat the handshake. Send stop exactly once, after start and all accepted audio.
    func stop() {
        flags.withLock { flags in
            guard !flags.isOver, !flags.stopRequested else { return }
            flags.stopRequested = true
            if flags.isOpen { send(["type": "stop"]) }
        }
    }

    /// Answers a `confirmRequest`.
    func confirm(id: String, approve: Bool) {
        send(["type": "confirm", "id": id, "approve": approve])
    }

    /// Agent: the host forgets this session's exchanges, after answering
    /// what was already asked.
    func reset() {
        send(["type": "reset"])
    }

    /// Drops the session without waiting for the host. No more events follow.
    func cancel() {
        guard flags.withLock({ flags in
            defer { flags.isOver = true }
            return !flags.isOver
        }) else { return }
        task?.cancel(with: .goingAway, reason: nil)
        session?.invalidateAndCancel()
    }

    // MARK: - URLSessionWebSocketDelegate (on `queue`)

    func urlSession(_ session: URLSession, webSocketTask: URLSessionWebSocketTask, didOpenWithProtocol protocol: String?) {
        // The task sends frames in the order they are queued: start, then the
        // startup audio, all under the lock, so sendAudio (on the audio
        // thread) queues nothing of its own until isOpen is set.
        flags.withLock { flags in
            guard !flags.isOver, !flags.isOpen else { return }
            task?.send(.string(startMessage)) { _ in }
            for data in flags.pending { task?.send(.data(data)) { _ in } }
            flags.pending = []
            flags.pendingBytes = 0
            flags.isOpen = true
            if flags.stopRequested { send(["type": "stop"]) }
        }
    }

    func urlSession(_ session: URLSession, task: URLSessionTask, didCompleteWithError error: Error?) {
        finish(.failed(error?.localizedDescription ?? "The host closed the session."))
    }

    // MARK: - Receiving (on `queue`)

    private func receive() {
        task?.receive { [weak self] result in
            guard let self else { return }
            switch result {
            case .failure(let error):
                self.finish(.failed(error.localizedDescription))
            case .success(.string(let text)):
                self.handle(text)
                if !self.flags.withLock({ $0.isOver }) { self.receive() }
            case .success:
                self.receive()  // the host sends only text frames
            }
        }
    }

    private func handle(_ text: String) {
        guard let object = try? JSONSerialization.jsonObject(with: Data(text.utf8)) as? [String: Any],
              let type = object["type"] as? String else { return }
        switch type {
        case "ready":
            deliver(.ready)
        case "speech_start":
            deliver(.speechStart)
        case "partial":
            deliver(.partial(object["text"] as? String ?? ""))
        case "speech_end":
            if let n = object["utterance"] as? Int, let start = object["start_ms"] as? Int, let end = object["end_ms"] as? Int {
                spans[n] = (start, end)
            }
            deliver(.speechEnd)
        case "speech_dropped":
            deliver(.speechDropped)
        case "delta":
            deliver(.answerDelta(object["text"] as? String ?? ""))
        case "confirm":
            guard let id = object["id"] as? String else { break }
            deliver(.confirmRequest(id: id, label: Self.actionLabel(object),
                                    timeoutSeconds: object["timeout_s"] as? Int ?? 60))
        case "transcript" where object["answer"] != nil:
            deliver(.confirmAnswered)
        case "final":
            if let n = object["utterance"] as? Int { spans[n] = nil }
            deliver(Self.finalEvent(object["result"] as? [String: Any]))
        case "error":
            let error = object["error"] as? [String: Any]
            let message = error?["message"] as? String ?? "The host reported an error."
            // With an utterance number, one sentence failed; without one, the
            // whole session did, and the host closes the socket next.
            if let n = object["utterance"] as? Int {
                let span = spans.removeValue(forKey: n)
                let pcm = error?["retryable"] as? Bool == true ? span.flatMap { audio.slice(startMs: $0.start, endMs: $0.end) } : nil
                deliver(.sentenceFailed(message, retry: pcm.map { SentenceAudio(wav: SessionAudio.wav($0), options: options) }))
            } else {
                finish(.failed(message))
            }
        case "done":
            finish(.done)
        default:
            break  // transcript: not used yet
        }
    }

    /// The event for a `final`'s result.
    static func finalEvent(_ result: [String: Any]?) -> Event {
        let raw = result?["raw"] as? String ?? ""
        let warnings = result?["warnings"] as? [String] ?? []
        if warnings.contains("translate_failed") { return .translationFailed(raw: raw) }
        if warnings.contains("summarize_failed") { return .summaryFailed(raw: raw) }
        return .transcript(result?["text"] as? String ?? "", raw: raw, notes: result?["notes"] as? [String] ?? [],
                           cleanUpFailed: warnings.contains("polish_failed"))
    }

    /// What a `confirm` event's action would do, for the user:
    /// "mac: open_url (url: https://example.com)". The label alone doesn't
    /// say it.
    static func actionLabel(_ event: [String: Any]) -> String {
        let label = event["label"] as? String ?? event["name"] as? String ?? "?"
        let arguments = (event["arguments"] as? [String: Any] ?? [:]).sorted { $0.key < $1.key }
            .map { "\($0.key): \($0.value)" }.joined(separator: ", ")
        return arguments.isEmpty ? label : "\(label) (\(arguments))"
    }

    private func send(_ object: [String: Any]) {
        guard let data = try? JSONSerialization.data(withJSONObject: object) else { return }
        task?.send(.string(String(decoding: data, as: UTF8.self))) { _ in }
    }

    private func deliver(_ event: Event) {
        let onEvent = onEvent
        DispatchQueue.main.async {
            MainActor.assumeIsolated { onEvent(event) }
        }
    }

    /// Reports the end of the session once, and releases the URLSession,
    /// which otherwise keeps itself and this delegate alive.
    private func finish(_ event: Event) {
        guard flags.withLock({ flags in
            defer { flags.isOver = true }
            return !flags.isOver
        }) else { return }
        deliver(event)
        session?.finishTasksAndInvalidate()
    }
}
