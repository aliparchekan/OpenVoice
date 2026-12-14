import Testing
@testable import OpenVoice

/// #217: Agent waits longer for a pause, and longer before it stops listening.
struct AgentPausesTests {
    @Test func agentWaitsAtLeastOneAndAHalfSecondsForAPause() {
        #expect(DictationController.endSilenceMs(for: .respond, setting: 512) == 1500)
        #expect(DictationController.endSilenceMs(for: .respond, setting: 1800) == 1800)
        #expect(DictationController.endSilenceMs(for: .transcribe, setting: 512) == 512)
        #expect(DictationController.endSilenceMs(for: .translate, setting: 300) == 300)
    }

    @Test func agentStopsAfterThirtySecondsOfSilenceTheOthersAfterEight() {
        #expect(DictationController.silenceTimeout(for: .respond) == .seconds(30))
        #expect(DictationController.silenceTimeout(for: .transcribe) == .seconds(8))
        #expect(DictationController.silenceTimeout(for: .translate) == .seconds(8))
    }
}
