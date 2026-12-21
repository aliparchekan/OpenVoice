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
        let choosing = ["Choose Apps", "选择具体的应用"]
        #expect(choosing.contains { PermissionGuide.steps(.accessibility, choosesApps: true).contains($0) })
        #expect(!choosing.contains { PermissionGuide.steps(.inputMonitoring, choosesApps: true).contains($0) })
    }
}
