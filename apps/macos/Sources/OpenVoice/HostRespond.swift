import Foundation

/// A typed question in Agent: `POST /v1/respond?stream=1`, with the answer
/// streamed back as server-sent events (docs/reference.md, respond mode).
/// The same answers as a spoken question, without audio.
@MainActor
enum HostRespond {
    enum Event: Equatable {
        /// A piece of the answer as it is written.
        case delta(String)
        /// An action waits for the user's OK (`POST /v1/confirm`).
        case confirm(id: String, label: String)
        /// Labs: a computer-use task began / is about to act / ended (see HostListenSession.Event).
        case taskStarted(String)
        case step(String)
        case taskEnded(status: String, text: String, alwaysApps: [String])
        /// A task's question with `choices` (`POST /v1/confirm` with a `choice`).
        case choice(id: String, kind: String, label: String, choices: [String])
        /// The whole answer, and the notes it came from.
        case final(text: String, notes: [String])
        case failed(String)
    }

    /// Asks `text`, after `history`, and streams what the host sends. The
    /// stream ends after `final` or `failed`; cancelling it stops the request,
    /// and the host stops the model.
    static func ask(_ text: String, history: [[String: String]], computer: [String: Any]? = nil, hostBaseURL: URL) -> AsyncStream<Event> {
        AsyncStream { continuation in
            let task = Task {
                do {
                    let url = HostAddress.httpURL(hostBaseURL).appending(path: "v1/respond")
                        .appending(queryItems: [URLQueryItem(name: "stream", value: "1")])
                    var body: [String: Any] = ["text": text, "history": history]
                    if let computer { body["computer"] = computer }
                    var request = URLRequest(url: url, timeoutInterval: 300)
                    request.httpMethod = "POST"
                    request.setValue("application/json", forHTTPHeaderField: "Content-Type")
                    request.httpBody = try JSONSerialization.data(withJSONObject: body)
                    let (bytes, response) = try await URLSession.shared.bytes(for: request)
                    guard let status = (response as? HTTPURLResponse)?.statusCode, status == 200 else {
                        var body = Data()
                        for try await byte in bytes { body.append(byte) }
                        continuation.yield(.failed(errorMessage(in: body) ?? tr("The host refused the question.", "Host 拒绝了这个问题。")))
                        continuation.finish()
                        return
                    }
                    var name = ""
                    for try await line in bytes.lines {
                        if line.hasPrefix("event:") {
                            name = line.dropFirst(6).trimmingCharacters(in: .whitespaces)
                        } else if line.hasPrefix("data:"), let event = event(name, data: String(line.dropFirst(5))) {
                            continuation.yield(event)
                            if case .final = event { continuation.finish(); return }
                            if case .failed = event { continuation.finish(); return }
                        }
                    }
                    continuation.yield(.failed(tr("The host closed the answer.", "Host 关闭了回答。")))
                } catch {
                    if !Task.isCancelled { continuation.yield(.failed(error.localizedDescription)) }
                }
                continuation.finish()
            }
            continuation.onTermination = { _ in task.cancel() }
        }
    }

    /// What became of an answer or a Stop. `delivered` says that the host has it, not that the task has ended: its
    /// `ended` event says that.
    enum Delivery: Equatable, Sendable {
        case delivered
        /// The host has no such question, or no task: it was over already.
        case gone
        case failed
    }

    nonisolated static func delivery(status: Int?) -> Delivery {
        switch status {
        case .some(200..<300): .delivered
        case .some(404): .gone
        default: .failed
        }
    }

    private static func deliver(_ request: URLRequest) async -> Delivery {
        let response = try? await URLSession.shared.data(for: request).1
        return delivery(status: (response as? HTTPURLResponse)?.statusCode)
    }

    /// Answers an action's `confirm` event: `approve`, or the `choice` of a task question.
    static func confirm(id: String, approve: Bool? = nil, choice: String? = nil, hostBaseURL: URL) async -> Delivery {
        var request = URLRequest(url: HostAddress.httpURL(hostBaseURL).appending(path: "v1/confirm"), timeoutInterval: 10)
        request.httpMethod = "POST"
        request.setValue("application/json", forHTTPHeaderField: "Content-Type")
        var body: [String: Any] = ["id": id]
        if let approve { body["approve"] = approve }
        if let choice { body["choice"] = choice }
        request.httpBody = try? JSONSerialization.data(withJSONObject: body)
        return await deliver(request)
    }

    /// Stops the computer-use task of a typed question (`POST /v1/task/stop`).
    static func stopTask(hostBaseURL: URL) async -> Delivery {
        var request = URLRequest(url: HostAddress.httpURL(hostBaseURL).appending(path: "v1/task/stop"), timeoutInterval: 10)
        request.httpMethod = "POST"
        return await deliver(request)
    }

    /// The event a server-sent `event:` name and `data:` JSON stand for; nil
    /// for one Agent doesn't show (`tool`) or can't read.
    static func event(_ name: String, data: String) -> Event? {
        guard let object = try? JSONSerialization.jsonObject(with: Data(data.utf8)) as? [String: Any] else { return nil }
        switch name {
        case "delta":
            return (object["text"] as? String).map(Event.delta)
        case "task", "step", "confirm":
            // The same shapes as on the socket.
            var object = object
            object["type"] = name
            switch HostListenSession.taskEvent(object) {
            case .taskStarted(let text): return .taskStarted(text)
            case .taskStep(let text): return .step(text)
            case .taskEnded(let status, let text, let apps): return .taskEnded(status: status, text: text, alwaysApps: apps)
            case .choiceRequest(let id, let kind, let label, let choices, _): return .choice(id: id, kind: kind, label: label, choices: choices)
            default: break
            }
            guard name == "confirm", let id = object["id"] as? String else { return nil }
            return .confirm(id: id, label: object["label"] as? String ?? object["name"] as? String ?? id)
        case "final":
            return .final(text: object["text"] as? String ?? "", notes: object["notes"] as? [String] ?? [])
        case "error":
            return .failed(object["message"] as? String ?? tr("The host reported an error.", "Host 报告了错误。"))
        default:
            return nil
        }
    }

    /// The message in an HTTP error body, `{"error": {"code", "message"}}`.
    static func errorMessage(in body: Data) -> String? {
        let object = try? JSONSerialization.jsonObject(with: body) as? [String: Any]
        return (object?["error"] as? [String: Any])?["message"] as? String
    }
}
