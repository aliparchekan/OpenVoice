import AppKit
import Testing
@testable import OpenVoice

/// What is pasted, piece by piece, for sentences recognized one at a time.
private func pasted(_ sentences: [String]) -> [String] {
    var joiner = SentenceJoiner()
    return sentences.map { joiner.next($0) } + [joiner.finish()]
}

/// The same, pasted as they come: each piece, with ⌫ for each character deleted before it.
private func pastedAtOnce(_ sentences: [String]) -> [String] {
    var joiner = SentenceJoiner()
    return sentences.map { let piece = joiner.nextPasted($0); return String(repeating: "⌫", count: piece.delete) + piece.text }
}

@Suite struct SentenceJoinerTests {
    @Test func sentencesAreSpacedAndEachFullStopWaitsForTheNext() {
        // Qwen3-ASR's output for two sentences said with a pause between them.
        #expect(pasted(["The meeting moves to Thursday.", "Please tell the whole team."])
                == ["The meeting moves to Thursday", ". Please tell the whole team", "."])
        #expect(pasted(["Is it ready?", "Send it."]) == ["Is it ready?", " Send it", "."])
    }

    @Test func aPauseInTheMiddleOfASentenceBecomesAComma() {
        #expect(pasted(["I went to the store.", "And bought milk and eggs."])
                == ["I went to the store", ", and bought milk and eggs", "."])
        #expect(pasted(["我去了商店。", "然后买了一些牛奶。"]) == ["我去了商店", "，然后买了一些牛奶", "。"])
        // Only after a full stop: a question stays a question.
        #expect(pasted(["Is it ready?", "And who sent it?"]) == ["Is it ready?", " And who sent it?", ""])
        // "I" stays a capital.
        #expect(pasted(["We can go.", "But I need an hour."]) == ["We can go", ", but I need an hour", "."])
    }

    @Test func aQuestionAfterAFullStopIsNotJoined() {
        // Review on #216: "I left, when do we meet?" turned a question into a clause.
        #expect(pasted(["I left.", "When do we meet?"]) == ["I left", ". When do we meet?", ""])
        #expect(pasted(["The meeting is on Thursday.", "What time?"]) == ["The meeting is on Thursday", ". What time?", ""])
        #expect(pasted(["我走了。", "然后我们什么时候见？"]) == ["我走了", "。然后我们什么时候见？", ""])
        #expect(pasted(["I tried it.", "And who should I tell?"]) == ["I tried it", ". And who should I tell?", ""])
        // Question words aren't taken as a continuation any more.
        #expect(pasted(["I know.", "Where you live is far."]) == ["I know", ". Where you live is far", "."])
    }

    @Test func aFullStopOnItsOwnAddsNothing() {
        #expect(pasted(["I left.", ".", "Later I came back."]) == ["I left", "", ". Later I came back", "."])
        #expect(pasted(["。"]) == ["", ""])
    }

    @Test func chineseSentencesAreNotSpaced() {
        #expect(pasted(["会议改到周四。", "请告诉大家。"]) == ["会议改到周四", "。请告诉大家", "。"])
        #expect(pasted(["会议改到周四。", "Please tell the team."]) == ["会议改到周四", "。Please tell the team", "."])
    }

    @Test func spokenBreaksBecomeLineAndParagraphBreaks() {
        #expect(pasted(["Thanks for the update.", "New paragraph.", "I'll review it tomorrow."])
                == ["Thanks for the update", ".\n\n", "I'll review it tomorrow", "."])
        #expect(pasted(["I'm done for today. New line. See you tomorrow."])
                == ["I'm done for today.\nSee you tomorrow", "."])
        #expect(pasted(["First point.", "Next line.", "And the second."])
                == ["First point", ".\n", "And the second", "."])
        #expect(pasted(["第一点。", "换行。", "第二点。"]) == ["第一点", "。\n", "第二点", "。"])
        #expect(pasted(["结束了。另起一段。明天见。"]) == ["结束了。\n\n明天见", "。"])
        // A break said first has nothing before it to end.
        #expect(pasted(["New line.", "Hello."]) == ["\n", "Hello", "."])
    }

    @Test func aDraftIsJoinedTheSameWayWithItsFullStopAtTheEnd() {
        // After I confirm: the pieces collect in the draft, and the held full stop ends it.
        var joiner = SentenceJoiner()
        var draft = ""
        for sentence in ["I went to the store.", "And bought milk.", "New line.", "See you."] { draft += joiner.next(sentence) }
        #expect(draft + joiner.held == "I went to the store, and bought milk.\nSee you.")
        #expect(joiner.held == ".")
    }

    @Test func aPhraseThatOnlyContainsTheWordsIsLeftAlone() {
        #expect(pasted(["We launched a new line of shoes."]) == ["We launched a new line of shoes", "."])
        #expect(pasted(["Wait..."]) == ["Wait...", ""])
    }

    /// A sentence spoken after the cursor moved (another field, another app) starts afresh: none of the
    /// last field's full stop, comma, spacing or lowercasing (#216 review).
    @Test func aSentenceInANewFieldIsNotJoinedToTheLastOne() {
        func second(cursorStayed: Bool) -> String {
            var joiner = SentenceJoiner()
            _ = DictationController.nextPiece("I left.", joiner: &joiner, cursorStayed: true)
            let piece = DictationController.nextPiece("And came back.", joiner: &joiner, cursorStayed: cursorStayed)
            return String(repeating: "⌫", count: piece.delete) + piece.text
        }
        #expect(second(cursorStayed: true) == "⌫, and came back.")  // same field: joined
        #expect(second(cursorStayed: false) == "And came back.")  // another field in the same app, or another app: nothing deleted
        // Field B is a new field in the same app: a click or a key since the paste.
        #expect(!DictationController.cursorStayed(pastedInto: 42, frontApp: 42, inputSincePaste: true))
        var joiner = SentenceJoiner()
        _ = DictationController.nextPiece("我走了。", joiner: &joiner, cursorStayed: true)
        #expect(DictationController.nextPiece("然后回来了。", joiner: &joiner, cursorStayed: false).text == "然后回来了。")
    }

    /// Esc stops the session; it mustn't count as typing that moved the cursor, or the last full stop is lost.
    @Test func escAndOurOwnPasteDontMoveTheCursor() {
        #expect(!DictationController.movesCursor(.keyDown, keyCode: 53, fromUs: false))  // Esc
        #expect(DictationController.movesCursor(.keyDown, keyCode: 0, fromUs: false))  // "a"
        #expect(DictationController.movesCursor(.leftMouseDown, keyCode: nil, fromUs: false))
        #expect(!DictationController.movesCursor(.keyDown, keyCode: 9, fromUs: true))  // our ⌘V
    }

    /// The held full stop goes in only where its sentence went: same app in front, and no key or click sent elsewhere.
    @Test func aKeyAClickOrAnotherAppDropsTheHeldFullStop() {
        #expect(DictationController.cursorStayed(pastedInto: 42, frontApp: 42, inputSincePaste: false))
        #expect(!DictationController.cursorStayed(pastedInto: 42, frontApp: 42, inputSincePaste: true))  // typed, or clicked
        #expect(!DictationController.cursorStayed(pastedInto: 42, frontApp: 7, inputSincePaste: false))  // ⌘Tab
        #expect(!DictationController.cursorStayed(pastedInto: nil, frontApp: 7, inputSincePaste: false))
    }

    /// With nowhere to paste (Finder in front), the sentence as said is copied, not the piece joined to the one
    /// before, in one write that stays on this Mac.
    @Test @MainActor func aSentenceWithNowhereToPasteIsCopiedWhole() {
        let board = NSPasteboard(name: NSPasteboard.Name("openvoice-test-\(UUID().uuidString)"))
        defer { board.releaseGlobally() }
        var joiner = SentenceJoiner()
        _ = DictationController.nextPiece("I left.", joiner: &joiner, cursorStayed: true)
        #expect(DictationController.nextPiece("And came back.", joiner: &joiner, cursorStayed: true).text == ", and came back.")
        TextInjector.copyInstead("And came back.", to: board)
        #expect(board.string(forType: .string) == "And came back.")
        #expect(board.pasteboardItems?.count == 1)
    }

    /// Pasted as they come, a sentence goes in with its full stop at once: the release gate times the whole
    /// sentence (#216 review). A sentence that carries on deletes that full stop and pastes a comma.
    @Test func aSentenceIsPastedWithItsFullStopAtOnce() {
        #expect(pastedAtOnce(["The quick brown fox jumps over the lazy dog."]) == ["The quick brown fox jumps over the lazy dog."])
        #expect(pastedAtOnce(["I went to the store.", "And bought milk and eggs."])
                == ["I went to the store.", "⌫, and bought milk and eggs."])
        #expect(pastedAtOnce(["The meeting moves to Thursday.", "Please tell the whole team."])
                == ["The meeting moves to Thursday.", " Please tell the whole team."])
        #expect(pastedAtOnce(["我去了商店。", "然后买了一些牛奶。"]) == ["我去了商店。", "⌫，然后买了一些牛奶。"])
        #expect(pastedAtOnce(["I left.", "And who should I tell?"]) == ["I left.", " And who should I tell?"])
        #expect(pastedAtOnce(["Thanks.", "New paragraph.", "See you."]) == ["Thanks.", "\n\n", "See you."])
        #expect(pastedAtOnce(["I left.", ".", "Later I came back."]) == ["I left.", "", " Later I came back."])
    }

    /// Words that often start a sentence of their own don't join it to the one before (#216 review).
    @Test func sentencesThatStartOnTheirOwnAreNotJoined() {
        #expect(pasted(["The build is done.", "So far, nothing broke."]) == ["The build is done", ". So far, nothing broke", "."])
        #expect(pasted(["I left.", "If you need me, call."]) == ["I left", ". If you need me, call", "."])
        #expect(pasted(["会议结束了。", "但丁是诗人。"]) == ["会议结束了", "。但丁是诗人", "。"])
        #expect(pasted(["我很累。", "但是我还在工作。"]) == ["我很累", "，但是我还在工作", "。"])  // still joined
    }
}
