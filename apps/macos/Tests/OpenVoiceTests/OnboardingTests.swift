import AppKit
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

    /// #292: closing the window or quitting leaves it to open again.
    @Test func onlyDoneAndDontShowAgainFinishTheWalkthrough() {
        #expect(OnboardingRules.finishes(.done))
        #expect(OnboardingRules.finishes(.dontShowAgain))
        #expect(!OnboardingRules.finishes(.closed))
        #expect(!OnboardingRules.finishes(.quit))
    }

    @Test func anUnfinishedWalkthroughOpensAtLaunchAndOnReopen() {
        for request in [OnboardingRules.Request.launch, .reopen, .menu] {
            #expect(OnboardingRules.opening(request, completed: false, recording: false) == .now)
        }
    }

    @Test func aFinishedWalkthroughOpensOnlyFromTheMenu() {
        #expect(OnboardingRules.opening(.launch, completed: true, recording: false) == .no)
        #expect(OnboardingRules.opening(.reopen, completed: true, recording: false) == .no)
        #expect(OnboardingRules.opening(.menu, completed: true, recording: false) == .now)
    }

    /// Its first stages hide the Agent window and its stop button (#300 review).
    @Test func itWaitsForARecordingToEnd() {
        for request in [OnboardingRules.Request.launch, .reopen, .menu] {
            #expect(OnboardingRules.opening(request, completed: false, recording: true) == .afterRecording)
        }
        #expect(OnboardingRules.opening(.menu, completed: true, recording: true) == .afterRecording)
        #expect(OnboardingRules.opening(.reopen, completed: true, recording: true) == .no)
    }

    @MainActor @Test func openingTheAppAgainAsksForTheWalkthrough() async {
        var posted = 0
        let observer = NotificationCenter.default.addObserver(
            forName: AppDelegate.reopened, object: nil, queue: nil) { _ in posted += 1 }
        defer { NotificationCenter.default.removeObserver(observer) }
        #expect(AppDelegate().applicationShouldHandleReopen(NSApplication.shared, hasVisibleWindows: false))
        #expect(posted == 1)
    }

    @Test func nothingIsBlockedOnceTheWalkthroughIsClosed() {
        for window in OnboardingRules.OtherWindow.allCases {
            #expect(!OnboardingRules.blocks(window, during: nil))
        }
    }
}
