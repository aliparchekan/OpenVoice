import Foundation
import Testing
@testable import OpenVoice

/// Each invocation owns one domain, including when nested or run in parallel.
func withTestDefaults(_ body: (UserDefaults) throws -> Void) throws {
    let suite = "OpenVoiceTests." + UUID().uuidString
    let defaults = try #require(UserDefaults(suiteName: suite))
    defer { defaults.removePersistentDomain(forName: suite) }
    try body(defaults)
}

struct AppSettingsTests {
    @Test @MainActor func dictationChoicesPersistAcrossSettingsInstances() throws {
        try withTestDefaults { defaults in
            let settings = AppSettings(defaults: defaults)
            settings.holdToTalk = true
            settings.insertMode = .afterConfirm
            #expect(defaults.object(forKey: "holdToTalk") as? Bool == true)
            #expect(defaults.string(forKey: "insertMode") == "afterConfirm")

            let reopened = AppSettings(defaults: defaults)
            #expect(reopened.holdToTalk)
            #expect(reopened.insertMode == .afterConfirm)
        }
    }

    @Test @MainActor func theTalkModelAndItsAddressStayInTheirStore() throws {
        try withTestDefaults { defaults in
            let settings = AppSettings(defaults: defaults)
            #expect(settings.talkModel == .builtIn)
            settings.talkModel = .llada
            settings.talkAddress = "http://127.0.0.1:9000"
            let reopened = AppSettings(defaults: defaults)
            #expect(reopened.talkModel == .llada && reopened.talkAddress == "http://127.0.0.1:9000")
            // Another model's address is not kept for this one.
            reopened.talkModel = .miniCPM
            #expect(AppSettings(defaults: defaults).talkAddress == TalkModel.miniCPM.address)
        }
    }

    @Test @MainActor func savedPreferencesDoNotMaskFreshDefaults() throws {
        try withTestDefaults { saved in
            saved.set(true, forKey: "holdToTalk")
            saved.set("afterConfirm", forKey: "insertMode")
            saved.set("cohere", forKey: "speechModel")
            saved.set("vllm", forKey: "speechRuntime")
            saved.set("python", forKey: "hostImplementation")
            let existing = AppSettings(defaults: saved)
            #expect(existing.holdToTalk)
            #expect(existing.insertMode == .afterConfirm)
            #expect(existing.speechModel == .cohere)
            #expect(existing.speechRuntime == .vllm)
            #expect(existing.hostImplementation == .python)

            try withTestDefaults { fresh in
                let settings = AppSettings(defaults: fresh)
                #expect(settings.holdToTalk == false)
                #expect(settings.insertMode == .asYouSpeak)
                #expect(settings.speechModel == .qwen)
                #expect(settings.speechRuntime == .mlx)
                #expect(settings.hostImplementation == .rust)
                settings.cleanUp = false
                #expect(fresh.object(forKey: "cleanUp") as? Bool == false)
                #expect(AppSettings(defaults: saved).cleanUp)
            }

            // Read the store again after cleanup, not the cached properties.
            let reopened = AppSettings(defaults: saved)
            #expect(reopened.holdToTalk)
            #expect(reopened.insertMode == .afterConfirm)
            #expect(reopened.cleanUp)
        }
    }

    /// A Transcribe key saved as Left Command before Translate existed must
    /// not leave Translate's default on the same key.
    @Test func collidingHotkeyGetsTheFirstFreeKey() {
        #expect(AppSettings.free(.leftCommand, taken: [.leftOption]) == .leftCommand)
        #expect(AppSettings.free(.leftCommand, taken: [.leftCommand]) == .leftOption)
        #expect(AppSettings.free(.leftOption, taken: [.leftOption, .leftCommand]) == .leftControl)
    }
}
