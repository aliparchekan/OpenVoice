import Foundation

/// Labs: Agent operating Mac apps, through the host's computer-use engine. Off by default.
enum CUAInput: String, CaseIterable, Codable {
    case background, foreground
}

struct ComputerUseSettings: Codable, Equatable {
    var enabled = false
    var input = CUAInput.background
    /// Bundle ids the user approved for every task.
    var alwaysApps: [String] = []
    /// The python of an engine the user built; empty for the one in the app (HostSupervisor.bundledEngine).
    var enginePython = ""

    /// `options.computer` for the host: exactly these three keys (it rejects others). Only ids the host accepts, at
    /// most its cap: one bad id would fail every Agent start. There is no "never ask": every task asks.
    var options: [String: Any] {
        ["enabled": enabled, "input": input.rawValue,
         "apps": Array(alwaysApps.filter(Self.isBundleID).prefix(Self.maxApps))]
    }

    /// `options.computer` to send, or nil: only when on, the host offers it (HostStatus.offersComputerUse) and its
    /// model is ready (HostSupervisor.computerUseWait).
    func sent(hostOffers: Bool, modelReady: Bool) -> [String: Any]? { enabled && hostOffers && modelReady ? options : nil }

    /// The host's rule for `computer.apps`: at most 100 ids of letters, digits, dots and hyphens.
    static let maxApps = 100
    static func isBundleID(_ id: String) -> Bool {
        id.wholeMatch(of: /[A-Za-z0-9.\-]{1,200}/) != nil
    }

    // A file saved before a field existed decodes to that field's default.
    init() {}
    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        enabled = try c.decodeIfPresent(Bool.self, forKey: .enabled) ?? false
        input = try c.decodeIfPresent(CUAInput.self, forKey: .input) ?? .background
        alwaysApps = try c.decodeIfPresent([String].self, forKey: .alwaysApps) ?? []
        enginePython = try c.decodeIfPresent(String.self, forKey: .enginePython) ?? ""
    }

    /// Adds the bundle ids a task's "Always" answers approved, once each; ids the host would reject, or past its
    /// cap, are not kept.
    mutating func merge(alwaysApps added: [String]) {
        for app in added where Self.isBundleID(app) && !alwaysApps.contains(app) && alwaysApps.count < Self.maxApps {
            alwaysApps.append(app)
        }
    }

    /// The python that runs the engine: the user's, else the app's own. A path that names no file is none, not the
    /// app's: another engine than the one named would run.
    func engine(bundled: String?) -> String? {
        guard !enginePython.isEmpty else { return bundled }
        var isDirectory: ObjCBool = false
        return FileManager.default.fileExists(atPath: enginePython, isDirectory: &isDirectory) && !isDirectory.boolValue
            ? enginePython : nil
    }

    /// The host's switches: both only when on and there is an engine.
    func hostEnvironment(bundled: String?) -> [String: String] {
        guard enabled, let python = engine(bundled: bundled) else { return [:] }
        return ["OPENVOICE_LABS": "1", "OPENVOICE_CUA_PYTHON": python]
    }

    /// Asks for the helper app's permissions with the engine's own guide, which also puts the app in the lists of
    /// System Settings. `-I` as the host runs it: only that python's own packages.
    static func askForPermissions(python: String) async -> Permissions {
        let process = Process()
        let output = Pipe()
        // As the host starts the engine: without its token and keys, or another Python's settings.
        process.environment = ProcessInfo.processInfo.environment.filter {
            !$0.key.hasPrefix("OPENVOICE_") && !$0.key.hasPrefix("PYTHON")
        }
        process.standardOutput = output
        process.executableURL = URL(filePath: python)
        process.arguments = ["-I", "-c", "from computer_use_native_tools.native import permissions_cli; permissions_cli()", "--request"]
        return await withCheckedContinuation { done in
            process.terminationHandler = { ended in
                // It prints what it found, a line, before it ends with 1 for a missing permission.
                let found = !output.fileHandleForReading.availableData.isEmpty
                done.resume(returning: !found ? .failed : ended.terminationStatus == 0 ? .given : .missing)
            }
            do { try process.run() } catch {
                process.terminationHandler = nil
                done.resume(returning: .failed)
            }
        }
    }

    /// `given`: both, and no guide opened. `missing`: the guide is open. `failed`: the engine or its helper app didn't start.
    enum Permissions { case given, missing, failed }
}
