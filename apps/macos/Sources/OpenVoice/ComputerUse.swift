import Foundation

/// Labs: Agent operating Mac apps (docs/subsystems/computer-use.md). Off by default.
enum CUAInput: String, CaseIterable, Codable {
    case background, foreground
}

enum CUAApproval: String, CaseIterable, Codable {
    case task, auto
}

struct ComputerUseSettings: Codable, Equatable {
    var enabled = false
    var input = CUAInput.background
    var approval = CUAApproval.task
    /// Bundle ids the user approved for every task.
    var alwaysApps: [String] = []
    /// The engine venv's python; the host runs the engine with it.
    var enginePython = ""

    /// `options.computer` for the host: exactly these four keys (it rejects others).
    var options: [String: Any] {
        ["enabled": enabled, "input": input.rawValue, "approval": approval.rawValue, "apps": alwaysApps]
    }

    // A file saved before a field existed decodes to that field's default.
    init() {}
    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        enabled = try c.decodeIfPresent(Bool.self, forKey: .enabled) ?? false
        input = try c.decodeIfPresent(CUAInput.self, forKey: .input) ?? .background
        approval = try c.decodeIfPresent(CUAApproval.self, forKey: .approval) ?? .task
        alwaysApps = try c.decodeIfPresent([String].self, forKey: .alwaysApps) ?? []
        enginePython = try c.decodeIfPresent(String.self, forKey: .enginePython) ?? ""
    }

    /// Adds the bundle ids a task's "Always" answers approved, once each.
    mutating func merge(alwaysApps added: [String]) {
        for app in added where !alwaysApps.contains(app) { alwaysApps.append(app) }
    }

    /// The host's switches: both only when on and the engine's python exists.
    var hostEnvironment: [String: String] {
        var isDirectory: ObjCBool = false
        guard enabled, FileManager.default.fileExists(atPath: enginePython, isDirectory: &isDirectory), !isDirectory.boolValue
        else { return [:] }
        return ["OPENVOICE_LABS": "1", "OPENVOICE_CUA_PYTHON": enginePython]
    }
}
