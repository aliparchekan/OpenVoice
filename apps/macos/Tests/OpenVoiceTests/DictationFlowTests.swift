import Foundation
import Testing
@testable import OpenVoice

struct DictationFlowTests {
    @Test func draftSentencesAreSpacedExceptNextToChineseOrJapanese() {
        #expect(DictationController.joined("", "Hello.") == "Hello.")
        #expect(DictationController.joined("Hello.", "How are you?") == "Hello. How are you?")
        #expect(DictationController.joined("你好。", "今天怎么样？") == "你好。今天怎么样？")
        #expect(DictationController.joined("我们用 openJiuwen。", "It works.") == "我们用 openJiuwen。It works.")
        #expect(DictationController.joined("It works.", "很好。") == "It works.很好。")
    }

    @Test @MainActor func bothNewSettingsKeepTodaysBehaviourByDefault() {
        let defaults = UserDefaults.standard
        guard defaults.object(forKey: "holdToTalk") == nil, defaults.object(forKey: "insertMode") == nil else { return }
        #expect(AppSettings.shared.holdToTalk == false)
        #expect(AppSettings.shared.insertMode == .asYouSpeak)
    }
}
