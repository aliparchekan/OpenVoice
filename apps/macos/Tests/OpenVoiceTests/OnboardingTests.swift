import Testing
@testable import OpenVoice

@Suite struct OnboardingTests {
    @Test func aFreshInstallStartsAtWelcome() {
        #expect(OnboardingRules.firstStage(inputMonitoringRequested: false, completed: false) == .welcome)
    }

    @Test func afterReopeningItResumesAtPermissions() {
        #expect(OnboardingRules.firstStage(inputMonitoringRequested: true, completed: false) == .permissions)
    }

    @Test func settingsStayBlockedThroughoutTheWalkthrough() {
        for stage in OnboardingStage.allCases {
            #expect(OnboardingRules.blocks(.settings, during: stage))
            #expect(OnboardingRules.blocks(.permissionsCheck, during: stage))
        }
    }

    /// The Demo stage invites trying their hotkeys (#253).
    @Test func agentAndTranslateAreFreeFromTheDemoStageOn() {
        for window in [OnboardingRules.OtherWindow.agent, .translate] {
            for stage in [OnboardingStage.welcome, .permissions, .aiSetup, .shortcuts] {
                #expect(OnboardingRules.blocks(window, during: stage))
            }
            for stage in [OnboardingStage.demo, .personalize, .ready] {
                #expect(!OnboardingRules.blocks(window, during: stage))
            }
        }
    }

    @Test func nothingIsBlockedOnceTheWalkthroughIsClosed() {
        for window in OnboardingRules.OtherWindow.allCases {
            #expect(!OnboardingRules.blocks(window, during: nil))
        }
    }
}
