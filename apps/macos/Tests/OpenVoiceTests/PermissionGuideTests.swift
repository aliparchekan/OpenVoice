import Foundation
import Testing
@testable import OpenVoice

/// #287, #294: from macOS 27.3 the privacy lists take no dropped app, and Accessibility asks which apps to control.
@MainActor @Suite struct PermissionGuideTests {
    private func macOS(_ major: Int, _ minor: Int) -> OperatingSystemVersion {
        OperatingSystemVersion(majorVersion: major, minorVersion: minor, patchVersion: 0)
    }

    @Test func choosingAppsStartsWithMacOS27Point3() {
        #expect(!PermissionGuide.choosesApps(macOS(27, 2)))
        #expect(!PermissionGuide.choosesApps(macOS(26, 9)))
        #expect(PermissionGuide.choosesApps(macOS(27, 3)))
        #expect(PermissionGuide.choosesApps(macOS(28, 0)))
    }

    /// The words hold in English and Chinese, so the test doesn't depend on, or change, the app's language.
    private func saysDrag(_ steps: String) -> Bool { steps.contains("Drag") || steps.contains("拖") }

    @Test func beforeMacOS27Point3TheStepsSayDrag() {
        for list in [PermissionGuide.List.accessibility, .inputMonitoring] {
            let steps = PermissionGuide.steps(list, choosesApps: false)
            #expect(saysDrag(steps) && !steps.contains("+"))
        }
    }

    @Test func fromMacOS27Point3TheStepsUsePlusNotDrag() {
        for list in [PermissionGuide.List.accessibility, .inputMonitoring] {
            let steps = PermissionGuide.steps(list, choosesApps: true)
            #expect(steps.contains("+") && !saysDrag(steps))
        }
    }

    @Test func fromMacOS27Point3OnlyAccessibilityExplainsChoosingApps() {
        let choosing = ["Choose Apps", "选取App"]
        #expect(choosing.contains { PermissionGuide.steps(.accessibility, choosesApps: true).contains($0) })
        #expect(!choosing.contains { PermissionGuide.steps(.inputMonitoring, choosesApps: true).contains($0) })
    }

    @Test func fromMacOS27Point3AccessibilityNamesTheListSystemSettingsShows() {
        let steps = PermissionGuide.steps(.accessibility, choosesApps: true)
        #expect(steps.contains("System & App Protection Override") || steps.contains("系统与App保护覆盖"))
    }

    /// Offered once per app until OpenVoice is reopened, and never after Don't show again.
    @Test func anAppThatWasNotChosenIsOfferedOnce() {
        #expect(ChooseAppPrompt.shows("com.apple.Notes", offered: [], hidden: false))
        #expect(ChooseAppPrompt.shows("com.apple.Notes", offered: ["com.apple.mail"], hidden: false))
        #expect(!ChooseAppPrompt.shows("com.apple.Notes", offered: ["com.apple.Notes"], hidden: false))
        #expect(!ChooseAppPrompt.shows("com.apple.Notes", offered: [], hidden: true))
        #expect(PermissionGuide.adding("Notes").contains("Notes"))
    }

    /// Window-server rectangles count from the top of the main screen, AppKit's from its bottom.
    @Test func theHelperSitsCentredJustBelowSystemSettings() {
        let primary = CGRect(x: 0, y: 0, width: 1728, height: 1117)
        let screen = CGRect(x: 0, y: 0, width: 1728, height: 1080)
        let settings = CGRect(x: 20, y: 104, width: 740, height: 625)
        let origin = DragHelper.below(settings, size: CGSize(width: 340, height: 100), primary: primary, screen: screen)
        #expect(origin == NSPoint(x: 220, y: 1117 - 729 - 8 - 100))
    }

    @Test func theHelperStaysOnScreenWhenSystemSettingsFillsIt() {
        let primary = CGRect(x: 0, y: 0, width: 1728, height: 1117)
        let screen = CGRect(x: 0, y: 0, width: 1728, height: 1080)
        let settings = CGRect(x: 1500, y: 40, width: 740, height: 1070)
        let origin = DragHelper.below(settings, size: CGSize(width: 340, height: 100), primary: primary, screen: screen)
        #expect(origin == NSPoint(x: 1728 - 340, y: 0))
    }
}
