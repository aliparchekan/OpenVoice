import Testing
@testable import OpenVoice

struct AgentChatTests {
    /// A typed ask whose stream ends (failed, cancelled, host gone) without a task ended event leaves no task line
    /// or Stop button behind.
    @MainActor @Test func aTypedAskThatEndsClearsItsTask() {
        let chat = AgentChat.shared
        chat.taskStarted("Reply to Dana")
        chat.taskStepped("click Reply")
        chat.askEnded()
        #expect(chat.taskText == nil && chat.taskStep == "" && !chat.isAsking)
    }

    /// A question stays until the host has its answer: one that did not get there can be answered again.
    @MainActor @Test func anAnswerThatFailsLeavesItsQuestion() {
        let chat = AgentChat.shared
        defer { chat.onChoose = nil; chat.onConfirm = nil; chat.askEnded(); chat.dropDraft() }
        var sent: [(String, AgentChat.Done)] = []
        chat.onChoose = { _, choice, done in sent.append((choice, done)) }
        chat.askForChoice(id: "1", kind: "plan", label: "Open Notes?", choices: ["yes", "no"])
        chat.choose("yes")
        chat.choose("no")  // one at a time
        #expect(sent.map(\.0) == ["yes"] && chat.isSending && chat.pendingChoice?.id == "1")
        sent[0].1(.failed)
        #expect(chat.pendingChoice?.id == "1" && !chat.isSending && chat.undelivered != nil)
        chat.choose("yes")
        #expect(sent.count == 2 && chat.undelivered == nil)
        sent[1].1(.delivered)
        #expect(chat.pendingChoice == nil && chat.undelivered == nil)
        // A late report about an old question leaves the next one alone.
        chat.askForChoice(id: "2", kind: "app", label: "Use Notes?", choices: ["session", "no"])
        sent[0].1(.failed)
        #expect(chat.pendingChoice?.id == "2" && chat.undelivered == nil)
        // The host had it answered already.
        chat.choose("no")
        sent[2].1(.gone)
        #expect(chat.pendingChoice == nil && chat.undelivered == nil)
        // An action's OK, the same; without a session nothing can be sent.
        chat.onConfirm = nil
        chat.askForOK(id: "3", label: "Send it")
        chat.answer(approve: true)
        #expect(chat.pendingAction?.id == "3" && chat.undelivered != nil)
    }

    /// Sent is not stopped: the task line stays until the task has ended, and a Stop that failed says so.
    @MainActor @Test func aStopThatFailsIsShown() {
        let chat = AgentChat.shared
        defer { chat.onStopTask = nil; chat.askEnded() }
        var sent: [AgentChat.Done] = []
        chat.onStopTask = { sent.append($0) }
        chat.taskStarted("Reply to Dana")
        chat.stopTask()
        #expect(chat.isStopping)
        sent[0](.failed)
        #expect(!chat.isStopping && chat.undelivered != nil && chat.taskText != nil)
        chat.stopTask()
        sent[1](.delivered)
        #expect(chat.isStopping && chat.undelivered == nil && chat.taskText != nil)
        chat.taskEnded(alwaysApps: [])
        #expect(!chat.isStopping && chat.taskText == nil)
        // A failure reported after the task has ended is of no use.
        sent[0](.failed)
        #expect(chat.undelivered == nil)
    }

    /// An app taken off the list while a task runs is not put back by that task's end, and a session that still has
    /// the approval ends.
    @MainActor @Test func aRemovedAppStaysRemoved() {
        let chat = AgentChat.shared, saved = AppSettings.shared.computerUse
        var ended = 0
        chat.onEndSession = { ended += 1 }
        defer { AppSettings.shared.computerUse = saved; chat.onEndSession = nil; chat.sessionDidEnd() }
        AppSettings.shared.computerUse.alwaysApps = ["com.apple.mail", "com.apple.Notes"]
        chat.taskStarted("Reply to Dana")
        chat.revoke("com.apple.mail")
        #expect(ended == 0)  // no session runs
        chat.taskEnded(alwaysApps: ["com.apple.mail", "com.apple.Safari"])
        #expect(AppSettings.shared.computerUse.alwaysApps == ["com.apple.Notes", "com.apple.Safari"])
        // Approved again in a later task, it is kept.
        chat.taskStarted("Reply to Sam")
        chat.taskEnded(alwaysApps: ["com.apple.mail"])
        #expect(AppSettings.shared.computerUse.alwaysApps.contains("com.apple.mail"))
    }

    @Test func failedTurnsAreNotSentAsHistory() {
        let turns = [AgentTurn(question: "What time is it in Tokyo?", answer: "3 pm."),
                     AgentTurn(question: "And in Paris?", answer: "Failed: timeout", failed: true),
                     AgentTurn(question: "Shorter", answer: "(No answer.)", failed: true)]
        #expect(AgentChat.history(of: turns) == [["role": "user", "content": "What time is it in Tokyo?"],
                                                 ["role": "assistant", "content": "3 pm."]])
    }

    /// The host spots an answer written from notes in `history` by its exact
    /// text, so the notes it came from stay out of it.
    @Test func anAnswersNotesAreNotSentAsHistory() {
        let turns = [AgentTurn(question: "Guest Wi-Fi?", answer: "Maple-Guest.", notes: ["/notes/home/wifi.txt"])]
        #expect(AgentChat.history(of: turns) == [["role": "user", "content": "Guest Wi-Fi?"],
                                                 ["role": "assistant", "content": "Maple-Guest."]])
    }

    @Test func historyKeepsTheLatestTenAnsweredTurns() {
        let turns = (1...12).map { AgentTurn(question: "q\($0)", answer: "a\($0)") }
            + [AgentTurn(question: "q13", answer: "Failed: x", failed: true)]
        let history = AgentChat.history(of: turns)
        #expect(history.count == 20)
        #expect(history.first?["content"] == "q3")
        #expect(history.last?["content"] == "a12")
    }

    /// Reviewing first, a spoken question is only written down, cleaned up
    /// as Transcribe would be, and the host doesn't answer it.
    @Test func aQuestionToReviewIsOnlyWrittenDown() {
        #expect(HostListenSession.hostMode(.respond, cleanUp: true) == "respond")
        #expect(HostListenSession.hostMode(.respond, cleanUp: true, draft: true) == "polish")
        #expect(HostListenSession.hostMode(.respond, cleanUp: false, draft: true) == "transcribe")
        #expect(HostListenSession.hostMode(.transcribe, cleanUp: true) == "polish")
        #expect(HostListenSession.hostMode(.translate, cleanUp: true, draft: true) == "translate")
    }
}
