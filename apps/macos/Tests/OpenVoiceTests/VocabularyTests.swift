import Foundation
import Testing
@testable import OpenVoice

@MainActor
struct VocabularyTests {
    /// The host counts a term's length in code points: a decomposed é is
    /// one Character but two code points.
    @Test func lengthIsCountedAsTheHostCountsIt() {
        let vocabulary = Vocabulary.shared
        let decomposed = String(repeating: "e\u{301}", count: 60)
        #expect(decomposed.count == 60)
        #expect(!vocabulary.canAdd(decomposed))
        #expect(vocabulary.problem(decomposed) != nil)
        #expect(vocabulary.canAdd(String(repeating: "é", count: 100)))  // precomposed: 100 code points
        #expect(!vocabulary.canAdd("   "))
    }
}

@MainActor
struct VocabularyEntriesTests {
    /// Aliases are typed as one comma-separated line: blanks and repeats
    /// go, and the host takes at most 10 of at most 100 code points.
    @Test func aliasesAreParsedAsTheHostTakesThem() {
        #expect(Vocabulary.aliases(from: " work swarm, works for ,, Work Swarm ,") == ["work swarm", "works for"])
        #expect(Vocabulary.aliases(from: (1...12).map { "a\($0)" }.joined(separator: ",")).count == 10)
        #expect(Vocabulary.aliases(from: String(repeating: "x", count: 101) + ", ok") == ["ok"])
    }

    @Test func aShortcutNeedsBothSidesAndANewPhrase() {
        let taken = [Vocabulary.Replacement(say: "btw", write: "by the way")]
        #expect(Vocabulary.replacementProblem(say: "omw", write: "on my way", taken: taken) == nil)
        #expect(Vocabulary.replacementProblem(say: "BTW", write: "x", taken: taken) != nil)  // same phrase, any case
        #expect(Vocabulary.replacementProblem(say: " ", write: "x", taken: taken) != nil)
        #expect(Vocabulary.replacementProblem(say: "x", write: "", taken: taken) != nil)
        #expect(Vocabulary.replacementProblem(say: String(repeating: "x", count: 101), write: "y", taken: []) != nil)
        #expect(Vocabulary.replacementProblem(say: "x", write: String(repeating: "y", count: 2001), taken: []) != nil)
    }

    /// Terms carry their aliases; replacements go with every mode but Agent,
    /// where the host doesn't use them.
    @Test func theSessionSendsAliasesAndReplacements() throws {
        func options(_ mode: DictationMode) throws -> [String: Any] {
            let session = HostListenSession(hostBaseURL: URL(string: "http://127.0.0.1:9")!, mode: mode, outputLanguage: nil,
                                            endSilenceMs: 512,
                                            dictionary: [.init(term: "WorkSwarm", aliases: ["work swarm"]), .init(term: "Qwen", aliases: [])],
                                            replacements: [.init(say: "btw", write: "by the way")],
                                            speed: "accurate", cleanUp: true) { _ in }
            defer { session.cancel() }
            let start = try #require(JSONSerialization.jsonObject(with: Data(session.startMessage.utf8)) as? [String: Any])
            return try #require(start["options"] as? [String: Any])
        }
        let transcribe = try options(.transcribe)
        let dictionary = try #require(transcribe["dictionary"] as? [[String: Any]])
        #expect(dictionary.first?["term"] as? String == "WorkSwarm")
        #expect(dictionary.first?["aliases"] as? [String] == ["work swarm"])
        #expect(dictionary.last?["aliases"] == nil)
        #expect(transcribe["replacements"] as? [[String: String]] == [["say": "btw", "write": "by the way"]])
        #expect(try options(.respond)["replacements"] == nil)
    }
}
