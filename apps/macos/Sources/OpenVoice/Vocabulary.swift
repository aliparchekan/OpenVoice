import Foundation

/// Your vocabulary: names, jargon and abbreviations that are easy to
/// mis-hear, each with the ways it tends to be misheard (aliases). Each
/// session sends it as `options.dictionary`, and the host tells the speech
/// model to expect these words. Also your shortcuts, sent as
/// `options.replacements`: a phrase you say ("btw") and what to write
/// instead ("by the way").
@MainActor
final class Vocabulary: ObservableObject {
    static let shared = Vocabulary()

    /// A `DictTerm`.
    struct Term: Sendable {
        let term: String
        let aliases: [String]
    }

    /// A `Replacement`.
    struct Replacement: Codable, Equatable, Hashable, Sendable {
        let say: String
        let write: String
    }

    /// The host's limits for aliases (per word) and for shortcuts.
    nonisolated static let maxAliases = 10
    nonisolated static let maxShortcuts = 500
    nonisolated static let maxWriteLength = 2000

    /// The host's limits: 500 entries, 100 characters each, counted as the
    /// host counts them (Unicode code points): over it, the host rejects
    /// the whole session.
    nonisolated static let maxWords = 500
    nonisolated static let maxLength = 100

    @Published private(set) var words: [String] {
        didSet { UserDefaults.standard.set(words, forKey: "vocabulary") }
    }

    /// Each word's aliases, by word.
    @Published private(set) var aliases: [String: [String]] {
        didSet { UserDefaults.standard.set(aliases, forKey: "vocabularyAliases") }
    }

    @Published private(set) var replacements: [Replacement] {
        didSet { UserDefaults.standard.set(try? JSONEncoder().encode(replacements), forKey: "replacements") }
    }

    /// What a session sends as `options.dictionary`.
    var terms: [Term] { words.map { Term(term: $0, aliases: aliases[$0] ?? []) } }

    private init() {
        let defaults = UserDefaults.standard
        words = defaults.stringArray(forKey: "vocabulary") ?? []
        aliases = defaults.dictionary(forKey: "vocabularyAliases") as? [String: [String]] ?? [:]
        replacements = defaults.data(forKey: "replacements").flatMap { try? JSONDecoder().decode([Replacement].self, from: $0) } ?? []
    }

    /// Whether `word`, trimmed, can be added: not empty, and no `problem`.
    func canAdd(_ word: String) -> Bool {
        !word.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty && problem(word) == nil
    }

    /// Why `word` can't be added, if it can't: too long, there already, or
    /// the list is full.
    func problem(_ word: String) -> String? {
        let word = word.trimmingCharacters(in: .whitespacesAndNewlines)
        if word.unicodeScalars.count > Self.maxLength {
            return tr("Too long: at most \(Self.maxLength) characters.", "太长：最多 \(Self.maxLength) 个字符。")
        }
        if words.contains(word) { return tr("Already in the list.", "已在词库中。") }
        if words.count >= Self.maxWords { return tr("The list is full (\(Self.maxWords) words).", "词库已满（\(Self.maxWords) 个）。") }
        return nil
    }

    func add(_ word: String) {
        guard canAdd(word) else { return }
        words.append(word.trimmingCharacters(in: .whitespacesAndNewlines))
    }

    func remove(_ word: String) {
        words.removeAll { $0 == word }
        aliases[word] = nil
    }

    /// Sets `word`'s aliases from one comma-separated line.
    func setAliases(_ line: String, for word: String) {
        let parsed = Self.aliases(from: line)
        aliases[word] = parsed.isEmpty ? nil : parsed
    }

    /// The aliases in a comma-separated line, as the host takes them: blank
    /// and repeated ones (in any case) and ones over 100 characters left out,
    /// at most 10.
    nonisolated static func aliases(from line: String) -> [String] {
        var seen = Set<String>()
        let all = line.split(separator: ",").map { $0.trimmingCharacters(in: .whitespacesAndNewlines) }
            .filter { !$0.isEmpty && $0.unicodeScalars.count <= maxLength && seen.insert($0.lowercased()).inserted }
        return Array(all.prefix(maxAliases))
    }

    /// Why this shortcut can't be added, if it can't. The host matches
    /// `say` in any case, so two that differ only in case are one.
    static func replacementProblem(say: String, write: String, taken: [Replacement]) -> String? {
        let say = say.trimmingCharacters(in: .whitespacesAndNewlines)
        if say.isEmpty || write.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty {
            return tr("Fill in both sides.", "两边都要填写。")
        }
        if say.unicodeScalars.count > maxLength { return tr("What you say: at most 100 characters.", "说的内容：最多 100 个字符。") }
        if write.unicodeScalars.count > maxWriteLength { return tr("What to write: at most 2000 characters.", "写出的内容：最多 2000 个字符。") }
        if taken.contains(where: { $0.say.lowercased() == say.lowercased() }) { return tr("Already a shortcut.", "已有这个快捷短语。") }
        if taken.count >= maxShortcuts { return tr("The list is full (500 shortcuts).", "列表已满（500 条）。") }
        return nil
    }

    func addReplacement(say: String, write: String) {
        guard Self.replacementProblem(say: say, write: write, taken: replacements) == nil else { return }
        replacements.append(Replacement(say: say.trimmingCharacters(in: .whitespacesAndNewlines),
                                        write: write.trimmingCharacters(in: .whitespacesAndNewlines)))
    }

    func removeReplacement(_ replacement: Replacement) {
        replacements.removeAll { $0 == replacement }
    }
}
