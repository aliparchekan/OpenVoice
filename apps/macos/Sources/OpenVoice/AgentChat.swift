import AppKit
import SwiftUI

/// One question and its answer in the Agent window.
struct AgentTurn: Identifiable {
    let id = UUID()
    let date = Date()
    let question: String
    let answer: String
    /// No real answer ("(No answer.)", "Failed: …"): shown, but not sent as
    /// history, where the model would read it as its own reply.
    var failed = false
    /// The notes the answer came from (the result's `notes`), shown under it.
    /// Kept apart from `answer`: the host recognizes an answer written from
    /// notes in `history` by its exact text.
    var notes: [String] = []
    /// Asked about selected text: the answer can replace it (Replace).
    var replaceable = false
    /// What Replace did.
    var note: String?
}

/// The Agent window's conversation, for this run of the app. Each session
/// sends the latest turns as `history`, so a question can follow up on an
/// earlier one ("shorter", "now in Chinese"); Clear starts over.
@MainActor
final class AgentChat: ObservableObject {
    static let shared = AgentChat()

    @Published private(set) var turns: [AgentTurn] = []
    /// The question being heard, until its answer arrives.
    @Published private(set) var liveQuestion = ""
    /// The answer as the host writes it, replaced by the whole answer.
    @Published private(set) var liveAnswer = ""
    /// The host has the question and is working on the answer.
    @Published private(set) var isThinking = false
    /// From the hotkey tap that starts a session until it ends.
    @Published private(set) var isListening = false
    /// A typed question is being answered.
    @Published private(set) var isAsking = false
    /// The question box's text: typed, or spoken to review before asking.
    @Published var draftText = ""
    /// Counts the spoken words put into the box, so the view focuses it.
    @Published private(set) var draftFilled = 0
    /// An action waiting for the user's OK: its id and what it does.
    @Published private(set) var pendingAction: (id: String, label: String)?
    /// Sends the user's answer to `pendingAction`; set by DictationController.
    var onConfirm: ((String, Bool) -> Void)?
    /// Tells a running Agent session to forget; set by DictationController.
    var onClear: (() -> Void)?
    /// Puts the answer in place of the selection; set by DictationController.
    /// Returns what happened, to show under the answer.
    var onReplace: ((String) async -> String)?
    /// Starts or stops a spoken Agent session, as the Agent hotkey does;
    /// set by DictationController.
    var onMicrophone: (() -> Void)?

    private var window: NSWindow?
    private var asking: Task<Void, Never>?

    /// The Agent window, if it's open — for OnboardingView's focus-guarding.
    var visibleWindow: NSWindow? { window?.isVisible == true ? window : nil }

    private init() {}

    /// The latest 10 exchanges, as the host's `history` (at most 20 turns,
    /// 8000 characters each).
    var history: [[String: String]] {
        Self.history(of: turns)
    }

    nonisolated static func history(of turns: [AgentTurn]) -> [[String: String]] {
        turns.filter { !$0.failed }.suffix(10).flatMap { turn in
            [["role": "user", "content": String(turn.question.prefix(8000))],
             ["role": "assistant", "content": String(turn.answer.prefix(8000))]]
        }
    }

    /// Whether a question can be typed: not while one is heard or answered.
    var canAsk: Bool { !isListening && !isAsking }

    func sessionDidStart() {
        stopAsking()
        // Only the latest selection can still be there to replace.
        for index in turns.indices { turns[index].replaceable = false }
        show()
        isListening = true
        resetDraft()
    }

    /// Asks a typed question, after the conversation so far, the same way a
    /// spoken one is: the answer streams in, and an action waits for Allow.
    func ask(_ text: String) {
        let question = text.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !question.isEmpty, canAsk else { return }
        let supervisor = HostSupervisor.shared
        guard supervisor.hostIsUsable else {
            add(question: question, answer: tr("Failed: ", "失败：") + (supervisor.state == .starting
                ? tr("the host is still starting; try again in a moment.", "主机还在启动，请稍后再试。")
                : tr("the host isn't running: see Settings → Host.", "主机没有运行：见「设置 → 主机」。")), failed: true)
            return
        }
        // Only the text model answers a typed question.
        let local = StageEndpoints.shared.endpoints[.llm] == nil
        if local { supervisor.requestTextModel() }
        if local, let wait = HostSupervisor.wait(for: [.llm], in: supervisor.states) {
            add(question: question, answer: tr("Failed: ", "失败：") + DictationController.describe(wait), failed: true)
            return
        }
        let history = self.history
        resetDraft()
        liveQuestion = question
        isThinking = true
        isAsking = true
        asking = Task { [weak self] in
            for await event in HostRespond.ask(question, history: history, hostBaseURL: AppSettings.hostURL) {
                guard let self, !Task.isCancelled else { return }
                switch event {
                case .delta(let text):
                    answerDelta(text)
                case .confirm(let id, let label):
                    askForOK(id: id, label: label)
                case .final(let text, let notes):
                    let answer = text.trimmingCharacters(in: .whitespacesAndNewlines)
                    let shown = answer.isEmpty ? tr("(No answer.)", "（没有回答。）") : answer
                    add(question: question, answer: shown, failed: answer.isEmpty, notes: notes)
                    History.shared.add(question, mode: .respond, answer: shown)
                case .failed(let message):
                    add(question: question, answer: tr("Failed: ", "失败：") + message, failed: true)
                }
            }
            guard let self, !Task.isCancelled else { return }
            isAsking = false
            asking = nil
        }
    }

    /// Adds a spoken question to the box, after anything already there, and
    /// brings the window forward to check it: Return asks it, Esc clears it.
    func addToDraft(_ text: String) {
        liveQuestion = ""
        guard !text.isEmpty else { return }
        draftText = draftText.isEmpty ? text : draftText + " " + text
        draftFilled += 1
        open()
    }

    /// Stops a typed question being answered, and drops it.
    private func stopAsking() {
        guard let asking else { return }
        asking.cancel()
        self.asking = nil
        isAsking = false
        resetDraft()
    }

    func sessionDidEnd() {
        isListening = false
        resetDraft()
    }

    func hear(_ text: String) { liveQuestion = text }
    /// Drops the question being heard and anything shown for it: an empty
    /// result or a failure ends it with no answer.
    func dropDraft() { resetDraft() }
    func askForOK(id: String, label: String) {
        pendingAction = (id, label)
        isThinking = true
    }
    func actionSettled() { pendingAction = nil }
    func answer(approve: Bool) {
        guard let id = pendingAction?.id else { return }
        pendingAction = nil
        if isAsking {
            Task { await HostRespond.confirm(id: id, approve: approve, hostBaseURL: AppSettings.hostURL) }
        } else {
            onConfirm?(id, approve)
        }
    }
    func thinking() { isThinking = true }
    func answerDelta(_ text: String) { liveAnswer += text }

    func add(question: String, answer: String, failed: Bool = false, notes: [String] = [], replaceable: Bool = false) {
        resetDraft()
        turns.append(AgentTurn(question: question, answer: answer, failed: failed, notes: notes,
                               replaceable: replaceable && !failed))
    }

    func replace(_ id: UUID) {
        guard let turn = turns.first(where: { $0.id == id }), turn.replaceable else { return }
        Task {
            let note = await onReplace?(turn.answer)
            guard let index = turns.firstIndex(where: { $0.id == id }) else { return }
            turns[index].replaceable = false
            turns[index].note = note
        }
    }

    /// During a session the host also forgets: `onClear` sends it `reset`.
    func clear() {
        stopAsking()
        turns = []
        onClear?()
    }

    private func resetDraft() {
        liveQuestion = ""
        liveAnswer = ""
        isThinking = false
        pendingAction = nil
    }

    /// A floating window at the right of the screen. Closing it only hides
    /// it: the next session brings the same conversation back.
    func show() {
        if StageEndpoints.shared.endpoints[.llm] == nil { HostSupervisor.shared.requestTextModel() }
        if window == nil {
            let window = NSWindow(contentRect: NSRect(x: 0, y: 0, width: 420, height: 560),
                                  styleMask: [.titled, .closable, .resizable, .miniaturizable],
                                  backing: .buffered, defer: false)
            window.title = "OpenVoice — Agent"
            window.contentView = NSHostingView(rootView: AgentChatView(chat: self))
            window.level = .floating
            window.isReleasedWhenClosed = false
            window.collectionBehavior = [.canJoinAllSpaces, .fullScreenAuxiliary]
            if let frame = NSScreen.main?.visibleFrame {
                window.setFrameOrigin(NSPoint(x: frame.maxX - 460, y: frame.minY + 80))
            }
            self.window = window
        }
        window?.orderFrontRegardless()
    }

    /// Shows the window from the menu, ready to type a question into.
    func open() {
        show()
        NSApp.activate()
        window?.makeKeyAndOrderFront(nil)
    }
}
