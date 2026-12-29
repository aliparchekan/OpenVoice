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
    /// Labs: the computer-use task running (its text), until it ends; nil when none runs.
    @Published private(set) var taskText: String?
    /// The task's latest step, as the host words it.
    @Published private(set) var taskStep = ""
    /// A task question waiting for a choice.
    @Published private(set) var pendingChoice: (id: String, kind: String, label: String, choices: [String])?
    /// An answer is on its way to the host: its buttons wait.
    @Published private(set) var isSending = false
    /// An answer or a Stop that did not reach the host, for the user to try again.
    @Published private(set) var undelivered: String?
    /// The host was told to stop the task, which ends once the action under way is done.
    @Published private(set) var isStopping = false
    /// Told whether what was sent reached the host.
    typealias Done = @MainActor @Sendable (HostRespond.Delivery) -> Void
    /// Stops the task of a listening session; set by DictationController.
    var onStopTask: ((@escaping Done) -> Void)?
    /// Sends the user's answer to `pendingAction`; set by DictationController.
    var onConfirm: ((String, Bool, @escaping Done) -> Void)?
    /// Sends the choice for `pendingChoice`; set by DictationController.
    var onChoose: ((String, String, @escaping Done) -> Void)?
    /// Ends a running Agent session, as the Agent hotkey does; set by DictationController.
    var onEndSession: (() -> Void)?
    /// Apps whose "Always" was taken back since the last task began: that task's answers don't bring them back.
    private var revoked: Set<String> = []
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
    /// The Agent window has the keyboard (Esc stops a typed task only then).
    var windowIsKey: Bool { window?.isKeyWindow ?? false }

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
        if let wait = supervisor.wait(for: [.llm]) {
            add(question: question, answer: tr("Failed: ", "失败：") + DictationController.describe(wait), failed: true)
            return
        }
        let history = self.history
        let computerOptions = AppSettings.shared.computerUse.sent(hostOffers: HostStatus.shared.offersComputerUse,
                                                                     modelReady: supervisor.computerUseWait == nil)
        resetDraft()
        liveQuestion = question
        isThinking = true
        isAsking = true
        supervisor.askStarted()
        asking = Task { [weak self] in
            for await event in HostRespond.ask(question, history: history, computer: computerOptions, hostBaseURL: AppSettings.hostURL) {
                guard let self, !Task.isCancelled else { return }
                switch event {
                case .delta(let text):
                    answerDelta(text)
                case .confirm(let id, let label):
                    askForOK(id: id, label: label)
                case .taskStarted(let text):
                    taskStarted(text)
                case .step(let text):
                    taskStepped(text)
                case .taskEnded(_, _, let apps):
                    taskEnded(alwaysApps: apps)
                case .choice(let id, let kind, let label, let choices):
                    askForChoice(id: id, kind: kind, label: label, choices: choices)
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
            askEnded()
        }
    }

    /// A typed ask is over. Its stream can end (failed, host gone) without a task ended event: the task line and
    /// its Stop button go with it.
    func askEnded() {
        isAsking = false
        asking = nil
        clearTask()
        HostSupervisor.shared.askEnded()
    }

    private func clearTask() {
        taskText = nil
        taskStep = ""
        pendingChoice = nil
        isSending = false
        isStopping = false
        undelivered = nil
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
        askEnded()
        resetDraft()
    }

    func sessionDidEnd() {
        isListening = false
        clearTask()
        resetDraft()
    }

    func hear(_ text: String) { liveQuestion = text }
    /// Drops the question being heard and anything shown for it: an empty
    /// result or a failure ends it with no answer.
    func dropDraft() { resetDraft() }
    func askForOK(id: String, label: String) {
        pendingAction = (id, label)
        newQuestion()
    }
    func actionSettled() { pendingAction = nil; pendingChoice = nil }
    func taskStepped(_ text: String) { taskStep = text }
    func taskStarted(_ text: String) {
        clearTask()
        taskText = text
        revoked = []
    }
    /// Keeps the apps approved "Always" for the next tasks; they travel in the options, not the environment.
    func taskEnded(alwaysApps: [String]) {
        clearTask()
        guard !alwaysApps.isEmpty else { return }
        var computer = AppSettings.shared.computerUse
        computer.merge(alwaysApps: alwaysApps.filter { !revoked.contains($0) })
        if computer != AppSettings.shared.computerUse { AppSettings.shared.computerUse = computer }
    }
    func askForChoice(id: String, kind: String, label: String, choices: [String]) {
        pendingChoice = (id, kind, label, choices)
        newQuestion()
    }
    /// What is still under way for the question before it does not hold this one up.
    private func newQuestion() {
        isThinking = true
        isSending = false
        undelivered = nil
    }
    /// Takes back an app's "Always". A running session, and the host until it quits, keep the approvals they have: the
    /// session ends, and the host starts again once nothing uses it.
    func revoke(_ app: String) {
        revoked.insert(app)
        AppSettings.shared.computerUse.alwaysApps.removeAll { $0 == app }
        if isListening { onEndSession?() }
        HostSupervisor.shared.approvalRemoved()
    }

    func choose(_ choice: String) {
        guard let id = pendingChoice?.id, !isSending else { return }
        isSending = true
        undelivered = nil
        send({ await HostRespond.confirm(id: id, choice: choice, hostBaseURL: AppSettings.hostURL) },
             onChoose.map { choose in { choose(id, choice, $0) } }) { [weak self] in self?.answered(id, $0) }
    }
    /// Stops the running task: over the socket in a listening session, over HTTP for a typed question.
    func stopTask() {
        guard taskText != nil else { return }
        isStopping = true
        undelivered = nil
        send({ await HostRespond.stopTask(hostBaseURL: AppSettings.hostURL) }, onStopTask) { [weak self] delivery in
            guard let self, delivery == .failed, taskText != nil else { return }
            isStopping = false
            undelivered = tr("Stop did not reach the host, so the task may still be running. Try again.",
                             "停止指令未能送达 host，任务可能仍在运行。请重试。")
        }
    }

    /// Over HTTP for a typed question; in a listening session over its socket, at once and in order.
    private func send(_ typed: @escaping @MainActor () async -> HostRespond.Delivery, _ spoken: ((@escaping Done) -> Void)?,
                      done: @escaping Done) {
        if isAsking {
            Task { done(await typed()) }
        } else if let spoken {
            spoken(done)
        } else {
            done(.failed)
        }
    }

    /// The question goes once the host has its answer; one that did not get there can be answered again.
    private func answered(_ id: String, _ delivery: HostRespond.Delivery) {
        guard pendingChoice?.id == id || pendingAction?.id == id else { return }
        isSending = false
        guard delivery != .failed else {
            undelivered = tr("Your answer did not reach the host. Try again.", "你的回答未能送达 host。请重试。")
            return
        }
        if pendingChoice?.id == id { pendingChoice = nil }
        if pendingAction?.id == id { pendingAction = nil }
    }

    /// The buttons of a task question: the host's `choices`, labelled for `kind`.
    static func choiceButtons(kind: String, choices: [String]) -> [(choice: String, label: String)] {
        choices.map { choice in
            switch choice {
            case "session": (choice, tr("This session", "本次会话"))
            case "always": (choice, tr("Always", "始终允许"))
            case "yes": (choice, tr("Do it", "执行"))
            case "no": (choice, kind == "app" ? tr("No", "不允许") : tr("Don't", "不要"))
            default: (choice, choice)
            }
        }
    }
    func answer(approve: Bool) {
        guard let id = pendingAction?.id, !isSending else { return }
        isSending = true
        undelivered = nil
        send({ await HostRespond.confirm(id: id, approve: approve, hostBaseURL: AppSettings.hostURL) },
             onConfirm.map { confirm in { confirm(id, approve, $0) } }) { [weak self] in self?.answered(id, $0) }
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
        pendingChoice = nil
        isSending = false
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

    /// Shows the window from the menu, ready to type a question into.
    func open() {
        show()
        NSApp.activate()
        window?.makeKeyAndOrderFront(nil)
    }
}
