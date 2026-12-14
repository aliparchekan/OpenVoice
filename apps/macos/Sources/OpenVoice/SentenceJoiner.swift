import Foundation

/// Joins a session's sentences as they are pasted one by one. The recognizer
/// writes each utterance as a whole sentence, so a pause mid-sentence ends in
/// a full stop ("I went to the store." "And bought milk."). The next sentence
/// shows how to join (#213): a comma before one that continues ("and",
/// "然后"), else the full stop and, between words, a space. A spoken "new
/// line" or "new paragraph" (换行, 另起一段) is a break.
struct SentenceJoiner {
    /// The last sentence's full stop: in a draft, not added yet; pasted as they come, in already, and
    /// deleted again if the next sentence carries on.
    private(set) var held = ""
    /// Nothing pasted yet, or the last piece ended a line: no space next.
    private var lineStart = true
    private var lastWasCJK = false

    /// What to paste now for the next recognized sentence.
    mutating func next(_ sentence: String) -> String {
        var text = Self.withBreaks(sentence.trimmingCharacters(in: .whitespaces))
        guard !text.isEmpty else { return "" }
        var mark = ""
        if let last = text.last, last == "。" || (last == "." && !text.hasSuffix("..")) {
            mark = String(last)
            text.removeLast()
        }
        // A full stop said on its own (recognizer noise): the one held already will do.
        guard !text.isEmpty else { return "" }
        var prefix = held
        var space = !lineStart && !lastWasCJK && !Self.isCJK(text.first)
        // A question is its own sentence, even after "and" ("I tried it. And who should I tell?").
        let question = text.hasSuffix("?") || text.hasSuffix("？")
        if !held.isEmpty, !question, let word = Self.continuation(text) {
            prefix = held == "。" ? "，" : ","
            if word.first?.isUppercase == true, word != "I" { text = word.lowercased() + text.dropFirst(word.count) }
        }
        if text.hasPrefix("\n") { space = false }
        held = mark
        lineStart = text.hasSuffix("\n")
        if lineStart { held = "" }
        lastWasCJK = Self.isCJK(text.last)
        return prefix + (space ? " " : "") + text
    }

    /// For sentences pasted as they come: each goes in with its full stop at once, so the whole sentence
    /// is there without a wait (#216 review: the release gate times it, full stop included). When the next
    /// one carries it on, that full stop is deleted first (`delete` characters before the cursor).
    mutating func nextPasted(_ sentence: String) -> (delete: Int, text: String) {
        let pasted = held
        let piece = next(sentence)
        guard !piece.isEmpty else { return (0, "") }
        if piece.hasPrefix(pasted) { return (0, String(piece.dropFirst(pasted.count)) + held) }
        return (pasted.count, piece + held)  // a comma in place of the full stop
    }

    /// The held full stop, to add once no sentence follows; empty after.
    mutating func finish() -> String {
        defer { held = "" }
        return held
    }

    private static let continuing: Set<String> = [
        // Not question words (who, when, which...): after a full stop they mostly start a question. Nor words
        // that often start a sentence of their own: so ("So far..."), if, while, unless, although, though,
        // until, plus; nor single characters such as 但, which also start other words (但丁) (#216 review).
        "and", "but", "or", "because", "then", "nor",
    ]
    private static let continuingCJK = ["然后", "但是", "所以", "因为", "而且", "并且", "或者", "还有", "那么", "不过", "可是", "然而"]

    /// The first word, if it carries on the sentence before.
    private static func continuation(_ text: String) -> String? {
        if let cjk = continuingCJK.first(where: { text.hasPrefix($0) }) { return cjk }
        let word = String(text.prefix { $0.isLetter })
        return continuing.contains(word.lowercased()) ? word : nil
    }

    /// A spoken break said as its own sentence, as the recognizer writes it
    /// ("New line.", "换行。"); the same words inside a sentence stay words.
    private static let breaks = try! NSRegularExpression(
        pattern: #"(?:^|(?<=[.!?。！？]))\s*(?:(new ?line|next line|换行|另起一行)|(new paragraph|next paragraph|另起一段|新段落|换段))(?:[.!?。！？]|$)\s*"#,
        options: [.caseInsensitive])

    static func withBreaks(_ text: String) -> String {
        let whole = NSRange(text.startIndex..., in: text)
        var out = text
        for m in breaks.matches(in: text, range: whole).reversed() {
            let paragraph = m.range(at: 2).location != NSNotFound
            out = (out as NSString).replacingCharacters(in: m.range, with: paragraph ? "\n\n" : "\n")
        }
        return out
    }

    private static func isCJK(_ c: Character?) -> Bool {
        guard let scalar = c?.unicodeScalars.first?.value else { return false }
        return (0x3000...0x303F).contains(scalar) || (0x3040...0x30FF).contains(scalar) || (0x3400...0x9FFF).contains(scalar)
            || (0xAC00...0xD7AF).contains(scalar) || (0xFF00...0xFFEF).contains(scalar)
    }
}
