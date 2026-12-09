import Foundation
import Testing
@testable import OpenVoice

struct AppContextTests {
    @Test func theFocusedAppAndASearchFieldAreSent() {
        #expect(AppContext.fields(bundleID: "com.apple.mail", subrole: nil) == ["app_id": "com.apple.mail"])
        #expect(AppContext.fields(bundleID: "com.apple.Safari", subrole: "AXSearchField")
                == ["app_id": "com.apple.Safari", "field_kind": "search"])
        // OpenVoice's own window, or no app at all: nowhere to describe.
        #expect(AppContext.fields(bundleID: "dev.openvoice.app", subrole: nil).isEmpty)
        #expect(AppContext.fields(bundleID: nil, subrole: "AXSearchField").isEmpty)
    }

    @Test func theSessionSendsIt() throws {
        let session = HostListenSession(hostBaseURL: URL(string: "http://127.0.0.1:9")!, mode: .transcribe, outputLanguage: nil,
                                        endSilenceMs: 512, dictionary: [], speed: "accurate", cleanUp: true,
                                        context: ["app_id": "com.apple.mail"]) { _ in }
        defer { session.cancel() }
        let start = try #require(JSONSerialization.jsonObject(with: Data(session.startMessage.utf8)) as? [String: Any])
        #expect((start["options"] as? [String: Any])?["context"] as? [String: String] == ["app_id": "com.apple.mail"])
    }
}

struct SelectionTests {
    /// A selection is edited only when there is one and the host takes it
    /// (at most 8000 code points); blank or too long, Agent answers as usual.
    @Test func onlyASelectionTheHostTakesIsEdited() {
        #expect(AppContext.selection("  Ship it on Friday. ") == "  Ship it on Friday. ")
        #expect(AppContext.selection(" \n ") == nil)
        #expect(AppContext.selection(nil) == nil)
        #expect(AppContext.selection(String(repeating: "x", count: 8000)) != nil)
        #expect(AppContext.selection(String(repeating: "x", count: 8001)) == nil)
    }
}
