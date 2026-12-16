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
