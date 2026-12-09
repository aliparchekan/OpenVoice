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
    /// An action waiting for the user's OK: its id and what it does.
    @Published private(set) var pendingAction: (id: String, label: String)?
    /// Sends the user's answer to `pendingAction`; set by DictationController.
    var onConfirm: ((String, Bool) -> Void)?
    /// Tells a running Agent session to forget; set by DictationController.
    var onClear: (() -> Void)?
    /// Puts the answer in place of the selection; set by DictationController.
    /// Returns what happened, to show under the answer.
    var onReplace: ((String) async -> String)?

    private var window: NSWindow?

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

    func sessionDidStart() {
        // Only the latest selection can still be there to replace.
        for index in turns.indices { turns[index].replaceable = false }
        show()
        isListening = true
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
        onConfirm?(id, approve)
    }
    func thinking() { isThinking = true }
    func answerDelta(_ text: String) { liveAnswer += text }

    func add(question: String, answer: String, failed: Bool = false, replaceable: Bool = false) {
        resetDraft()
        turns.append(AgentTurn(question: question, answer: answer, failed: failed, replaceable: replaceable && !failed))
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
}
