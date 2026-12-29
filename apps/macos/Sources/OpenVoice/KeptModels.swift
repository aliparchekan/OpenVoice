import Darwin
import Foundation

/// The model servers left running when the app quit (Settings → Keep models
/// loaded after quitting), for the next launch to use instead of loading
/// them again (#212). Written at quit, read and removed at launch.
struct KeptModels: Codable, Equatable {
    /// The app version that started them: another version starts its own.
    var version: String
    /// Each kept service (`HostSupervisor.Service` raw value) and its server's process.
    var servers: [String: pid_t]
    /// The kept text model runs with computer use's larger context (HostSupervisor.textModelArguments).
    var computerUse: Bool?

    static let file = FileManager.default.homeDirectoryForCurrentUser
        .appending(path: "Library/Application Support/OpenVoice/kept-models.json")

    static var appVersion: String {
        Bundle.main.object(forInfoDictionaryKey: "CFBundleVersion") as? String ?? "dev"
    }

    func save(to url: URL = file) throws {
        try FileManager.default.createDirectory(at: url.deletingLastPathComponent(), withIntermediateDirectories: true)
        try JSONEncoder().encode(self).write(to: url, options: .atomic)
    }

    /// What the last quit kept, if this version kept it.
    static func load(from url: URL = file, version: String = appVersion) -> KeptModels? {
        guard let data = try? Data(contentsOf: url), let kept = try? JSONDecoder().decode(KeptModels.self, from: data),
              kept.version == version
        else { return nil }
        return kept
    }

    static func remove(at url: URL = file) { try? FileManager.default.removeItem(at: url) }

    /// Of the processes on the app's Python, those to stop: all but the kept
    /// servers and what they started (vLLM's engine processes).
    static func leftovers(ours: [pid_t], kept: Set<pid_t>, parent: (pid_t) -> pid_t?) -> [pid_t] {
        ours.filter { pid in
            var next: pid_t? = pid
            for _ in 0..<16 {  // a few levels at most: server, engine, its helpers
                guard let current = next, current > 1 else { return true }
                if kept.contains(current) { return false }
                next = parent(current)
            }
            return true
        }
    }

    /// A process's parent, if it still runs.
    static func parent(of pid: pid_t) -> pid_t? {
        var info = proc_bsdinfo()
        let size = Int32(MemoryLayout<proc_bsdinfo>.size)
        guard proc_pidinfo(pid, PROC_PIDTBSDINFO, 0, &info, size) == size else { return nil }
        return pid_t(info.pbi_ppid)
    }
}
