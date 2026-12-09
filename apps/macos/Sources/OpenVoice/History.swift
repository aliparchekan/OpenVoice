import Foundation

struct HistoryEntry: Identifiable, Codable {
    let id: UUID
    let date: Date
    /// What was heard.
    let text: String
    /// Nil in entries saved before there was more than one mode.
    var mode: DictationMode?
    /// Translate's translation, which is what was pasted.
    var translation: String?
    /// Agent's answer to `text`.
    var answer: String?
    /// Summary's summary of `text`, which is what was pasted.
    var summary: String?

    /// What came of `text`, shown under it and copied: the translation,
    /// the answer or the summary.
    var output: String? { translation ?? answer ?? summary }
}

/// Every pasted sentence and Agent exchange, newest first, when
/// AppSettings.keepHistory is on: kept on this Mac only, in
/// ~/Library/Application Support/OpenVoice/history.json, the latest 200. The file is left out of Time Machine
/// backups, so Clear leaves no copy behind.
@MainActor
final class History: ObservableObject {
    static let shared = History()
    private static let maxEntries = 200

    @Published private(set) var entries: [HistoryEntry] = []
    private let fileURL: URL

    private init() {
        let dir = URL.applicationSupportDirectory.appendingPathComponent("OpenVoice", isDirectory: true)
        try? FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
        fileURL = dir.appendingPathComponent("history.json")
        // Off: nothing is kept, including what an earlier run kept.
        guard AppSettings.shared.keepHistory else {
            try? FileManager.default.removeItem(at: fileURL)
            return
        }
        guard let data = try? Data(contentsOf: fileURL) else { return }
        if let entries = try? JSONDecoder().decode([HistoryEntry].self, from: data) {
            self.entries = entries
        } else {
            // Unreadable (damaged, or from a newer version): set it aside
            // rather than overwrite it with the next entry.
            let aside = dir.appendingPathComponent("history.unreadable.json")
            try? FileManager.default.removeItem(at: aside)
            try? FileManager.default.moveItem(at: fileURL, to: aside)
        }
    }

    func add(_ text: String, mode: DictationMode, translation: String? = nil, answer: String? = nil, summary: String? = nil) {
        guard AppSettings.shared.keepHistory else { return }
        entries.insert(HistoryEntry(id: UUID(), date: .now, text: text, mode: mode, translation: translation, answer: answer,
                                    summary: summary), at: 0)
        entries = Array(entries.prefix(Self.maxEntries))
        save()
    }

    func remove(_ id: UUID) {
        entries.removeAll { $0.id == id }
        save()
    }

    /// The entries whose text or output contains `query`, in any case and
    /// with or without accents; all of them for an empty query.
    nonisolated static func matching(_ entries: [HistoryEntry], _ query: String) -> [HistoryEntry] {
        let query = query.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !query.isEmpty else { return entries }
        let has = { (text: String) in text.range(of: query, options: [.caseInsensitive, .diacriticInsensitive]) != nil }
        return entries.filter { has($0.text) || has($0.output ?? "") }
    }

    func clear() {
        entries = []
        save()
    }

    private func save() {
        guard let data = try? JSONEncoder().encode(entries) else { return }
        try? data.write(to: fileURL, options: .atomic)
        // Again after every write: an atomic write replaces the file.
        var values = URLResourceValues()
        values.isExcludedFromBackup = true
        var url = fileURL
        try? url.setResourceValues(values)
    }
}
