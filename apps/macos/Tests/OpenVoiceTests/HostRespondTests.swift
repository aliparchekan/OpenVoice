import Foundation
import Testing
@testable import OpenVoice

@MainActor
struct HostRespondTests {
    @Test func readsTheEventsAgentShows() {
        #expect(HostRespond.event("delta", data: #" {"text": "Otta"}"#) == .delta("Otta"))
        #expect(HostRespond.event("confirm", data: #"{"id": "c1", "name": "add_reminder", "label": "Add a reminder", "arguments": {}, "timeout_s": 60}"#)
                == .confirm(id: "c1", label: "Add a reminder"))
        #expect(HostRespond.event("final", data: #"{"mode": "respond", "raw": "Wi-Fi?", "text": "Maple-Guest.", "notes": ["/n/wifi.txt"]}"#)
                == .final(text: "Maple-Guest.", notes: ["/n/wifi.txt"]))
        #expect(HostRespond.event("error", data: #"{"code": "busy", "message": "The host is busy.", "retryable": true}"#)
                == .failed("The host is busy."))
    }

    @Test func skipsToolEventsAndWhatItCantRead() {
        #expect(HostRespond.event("tool", data: #"{"name": "web_search", "arguments": {}}"#) == nil)
        #expect(HostRespond.event("delta", data: "not json") == nil)
    }

    @Test func aFinalWithoutNotesHasNone() {
        #expect(HostRespond.event("final", data: #"{"text": ""}"#) == .final(text: "", notes: []))
    }

    @Test func readsTheMessageOfAnHTTPError() {
        let body = Data(#"{"error": {"code": "bad_request", "message": "Invalid request or options.", "retryable": false}}"#.utf8)
        #expect(HostRespond.errorMessage(in: body) == "Invalid request or options.")
        #expect(HostRespond.errorMessage(in: Data("oops".utf8)) == nil)
    }

    @Test func anAnswerIsDeliveredOnlyWhenTheHostTookIt() {
        #expect(HostRespond.delivery(status: 200) == .delivered)
        #expect(HostRespond.delivery(status: 404) == .gone)
        for status in [nil, 401, 429, 500, 503] { #expect(HostRespond.delivery(status: status) == .failed) }
    }
}
