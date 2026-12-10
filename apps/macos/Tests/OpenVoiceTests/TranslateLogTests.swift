import Foundation
import Testing
@testable import OpenVoice

struct TranslateLogTests {
    private func object(_ data: Data) -> [String: Any] {
        (try? JSONSerialization.jsonObject(with: data)) as? [String: Any] ?? [:]
    }

    @Test func aRetranslationSendsTheEditedTextTheLanguageAndTheVocabulary() {
        let body = object(TranslateLog.body(text: "We ship on Monday.", language: "zh", dictionary: ["openJiuwen"]))
        #expect(body["text"] as? String == "We ship on Monday.")
        #expect(body["output_language"] as? String == "zh")
        #expect(body["dictionary"] as? [[String: String]] == [["term": "openJiuwen"]])
        #expect(object(TranslateLog.body(text: "Hi", language: "en", dictionary: []))["dictionary"] == nil)
        // The host takes at most 8000 code points.
        #expect((object(TranslateLog.body(text: String(repeating: "字", count: 9000), language: "en", dictionary: []))["text"] as? String)?.count == 8000)
    }

    @Test func theTranslationOrTheHostsErrorIsRead() throws {
        let ok = Data(#"{"source": "你好", "text": " Hello. ", "output_language": "en"}"#.utf8)
        #expect(try TranslateLog.result(of: ok).get() == "Hello.")
        let error = Data(#"{"error": {"code": "backend_unavailable", "message": "Translator could not be reached."}}"#.utf8)
        #expect(throws: TranslateLog.Failure.self) { try TranslateLog.result(of: error).get() }
        if case .failure(let failure) = TranslateLog.result(of: error) { #expect(failure.message == "Translator could not be reached.") }
        if case .failure(let failure) = TranslateLog.result(of: Data(#"{"text": ""}"#.utf8)) { #expect(failure.message == "The host sent no translation.") }
    }
}
