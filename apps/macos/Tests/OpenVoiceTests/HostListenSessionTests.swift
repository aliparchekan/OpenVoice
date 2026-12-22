import Foundation
import Network
import Testing
@testable import OpenVoice

/// A WebSocket server on 127.0.0.1 that finishes each handshake only after
/// `delay`, and records the messages it receives.
private final class SlowHost: @unchecked Sendable {
    enum Message: Equatable { case text(String), data(Data) }

    let listener: NWListener
    private let queue = DispatchQueue(label: "SlowHost")
    private let lock = NSLock()
    private var messages: [Message] = []

    init(delay: TimeInterval) throws {
        let parameters = NWParameters.tcp
        parameters.defaultProtocolStack.applicationProtocols.insert(NWProtocolWebSocket.Options(), at: 0)
        parameters.requiredLocalEndpoint = .hostPort(host: "127.0.0.1", port: .any)
        listener = try NWListener(using: parameters)
        listener.newConnectionHandler = { [queue] connection in
            queue.asyncAfter(deadline: .now() + delay) {
                connection.start(queue: queue)
                self.receive(on: connection)
            }
        }
    }

    func start() async throws -> UInt16 {
        listener.start(queue: queue)
        for _ in 0..<200 {
            if let port = listener.port?.rawValue, port != 0 { return port }
            try await Task.sleep(for: .milliseconds(10))
        }
        throw CancellationError()
    }

    var received: [Message] { lock.withLock { messages } }

    private func receive(on connection: NWConnection) {
        connection.receiveMessage { [weak self] content, context, _, error in
            guard let self, error == nil else { return }
            let metadata = context?.protocolMetadata(definition: NWProtocolWebSocket.definition) as? NWProtocolWebSocket.Metadata
            if let content {
                let message: Message = metadata?.opcode == .text ? .text(String(decoding: content, as: UTF8.self)) : .data(content)
                lock.withLock { messages.append(message) }
            }
            receive(on: connection)
        }
    }
}

struct HostListenSessionTests {
    @Test func confirmActionLabel() {
        let event: [String: Any] = ["label": "mac: create_reminder", "name": "create_reminder",
                                    "arguments": ["title": "Call Ali", "due": "15:00"]]
        #expect(HostListenSession.actionLabel(event) == "mac: create_reminder (due: 15:00, title: Call Ali)")
        #expect(HostListenSession.actionLabel(["name": "now"]) == "now")
    }

    /// Clean-up turns Transcribe into the host's polish; it never changes
    /// Translate or Agent.
    @Test func cleanUpAsksForPolish() {
        #expect(HostListenSession.hostMode(.transcribe, cleanUp: true) == "polish")
        #expect(HostListenSession.hostMode(.transcribe, cleanUp: false) == "transcribe")
        #expect(HostListenSession.hostMode(.translate, cleanUp: true) == "translate")
        #expect(HostListenSession.hostMode(.respond, cleanUp: true) == "respond")
    }

    /// Summary is push-to-talk, so everything said between the two taps is
    /// one utterance, summarized once, in the chosen form.
    @Test func summaryIsOneUtteranceInTheChosenForm() throws {
        func start(_ mode: DictationMode, form: String?) throws -> [String: Any] {
            let session = HostListenSession(hostBaseURL: URL(string: "http://127.0.0.1:9")!, mode: mode, outputLanguage: nil,
                                            endSilenceMs: 512, dictionary: [], speed: "accurate", cleanUp: false, form: form) { _ in }
            defer { session.cancel() }
            return try #require(JSONSerialization.jsonObject(with: Data(session.startMessage.utf8)) as? [String: Any])
        }
        let summary = try start(.summarize, form: "bullets")
        let options = try #require(summary["options"] as? [String: Any])
        #expect(options["mode"] as? String == "summarize")
        #expect(options["form"] as? String == "bullets")
        #expect((summary["vad"] as? [String: Any])?["model"] as? String == "off")

        let transcribe = try start(.transcribe, form: nil)
        #expect((transcribe["options"] as? [String: Any])?["form"] == nil)
        #expect((transcribe["vad"] as? [String: Any])?["model"] as? String == "silero")
    }

    @Test func failedCleanUpKeepsTheTextAndAnIntentionalSkipIsQuiet() {
        for warning in ["polish_failed", "polish_not_needed"] {
            guard case .transcript(let text, let raw, _, let failed) = HostListenSession.finalEvent(
                ["text": "um hi", "raw": "um hi", "warnings": [warning]]) else {
                Issue.record("missing transcript"); return
            }
            #expect(text == "um hi" && raw == text)
            #expect(failed == (warning == "polish_failed"))
        }
    }

    /// A summary that failed carries the transcript as `text`: it must not
    /// be pasted as if it were the summary.
    @Test func failedSummaryIsItsOwnEvent() {
        guard case .summaryFailed(let raw) = HostListenSession.finalEvent(
            ["text": "uh the plan", "raw": "uh the plan", "warnings": ["summarize_failed"]]) else {
            Issue.record("not summaryFailed"); return
        }
        #expect(raw == "uh the plan")
        guard case .transcript(let text, _, _, _) = HostListenSession.finalEvent(
            ["text": "Short.", "raw": "Short.", "warnings": ["summary_not_needed"]]) else {
            Issue.record("a short summary is still pasted"); return
        }
        #expect(text == "Short.")
        guard case .transcript(_, _, let notes, _) = HostListenSession.finalEvent(
            ["text": "Friday.", "raw": "when is it", "notes": ["/n/plan.md"]]) else {
            Issue.record("not a transcript"); return
        }
        #expect(notes == ["/n/plan.md"])  // shown under Agent's answer
    }

    /// Audio from before the handshake finishes reaches the host after
    /// `start`, in order, so the first word isn't lost.
    @Test func audioBeforeHandshakeIsSentAfterStart() async throws {
        let host = try SlowHost(delay: 0.5)
        let port = try await host.start()
        let session = HostListenSession(hostBaseURL: URL(string: "http://127.0.0.1:\(port)")!, mode: .transcribe, outputLanguage: nil,
                                        endSilenceMs: 512, dictionary: [], speed: "accurate", cleanUp: true) { _ in }
        let chunks = (1...3).map { Data(repeating: UInt8($0), count: 3200) }
        for chunk in chunks { session.sendAudio(chunk) }

        try await Task.sleep(for: .milliseconds(150))
        #expect(host.received.isEmpty)  // still handshaking

        for _ in 0..<100 where host.received.count < 4 { try await Task.sleep(for: .milliseconds(20)) }
        let received = host.received
        session.cancel()
        host.listener.cancel()

        try #require(received.count == 4)
        guard case .text(let start) = received[0] else { Issue.record("first message isn't start"); return }
        #expect(start.contains("\"type\":\"start\""))
        #expect(start.contains("\"mode\":\"polish\""))
        #expect(Array(received.dropFirst()) == chunks.map { .data($0) })
    }

    @Test func releasingDuringHandshakeSendsStopOnceAfterAudio() async throws {
        let host = try SlowHost(delay: 0.25)
        let port = try await host.start()
        let session = HostListenSession(hostBaseURL: URL(string: "http://127.0.0.1:\(port)")!, mode: .transcribe, outputLanguage: nil,
                                        endSilenceMs: 512, dictionary: [], speed: "accurate", cleanUp: false,
                                        pushToTalk: true) { _ in }
        defer { session.cancel(); host.listener.cancel() }
        let chunk = Data(repeating: 1, count: 3200)
        session.sendAudio(chunk)
        session.stop()
        session.sendAudio(chunk)
        session.stop()
        for _ in 0..<100 where host.received.count < 3 { try await Task.sleep(for: .milliseconds(20)) }
        let messages = host.received
        try #require(messages.count == 3)
        #expect(messages[0] == .text(session.startMessage))
        #expect(messages[1] == .data(chunk))
        #expect(messages[2] == .text(#"{"type":"stop"}"#))
    }

    @Test func holdingStartsAPushToTalkSessionWithoutVoiceDetection() async throws {
        let host = try SlowHost(delay: 0)
        let port = try await host.start()
        let session = HostListenSession(hostBaseURL: URL(string: "http://127.0.0.1:\(port)")!, mode: .transcribe, outputLanguage: nil,
                                        endSilenceMs: 512, dictionary: [], speed: "accurate", cleanUp: true,
                                        pushToTalk: true) { _ in }
        for _ in 0..<100 where host.received.isEmpty { try await Task.sleep(for: .milliseconds(20)) }
        let received = host.received
        session.cancel()
        host.listener.cancel()
        guard case .text(let start)? = received.first,
              let vad = (try JSONSerialization.jsonObject(with: Data(start.utf8)) as? [String: Any])?["vad"] as? [String: Any]
        else { Issue.record("no start message"); return }
        #expect(vad["model"] as? String == "off")
        #expect(vad["end_silence_ms"] == nil)
    }
}
