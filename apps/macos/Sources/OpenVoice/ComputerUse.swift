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
        process.arguments = ["-I", "-c", "import sys; from computer_use_native_tools.native import permissions_cli; sys.exit(permissions_cli())", "--request"]
        return await withCheckedContinuation { done in
            process.terminationHandler = { ended in
                // It prints what it found, a line, before it ends with 1 for a missing permission.
                let found = output.fileHandleForReading.availableData
                done.resume(returning: found.isEmpty ? .failed : ended.terminationStatus == 0 ? .given : .missing(helper: helper(found)))
            }
            do { try process.run() } catch {
                process.terminationHandler = nil
                done.resume(returning: .failed)
            }
        }
    }

    /// `given`: both, and no guide opened. `missing`: the guide is open; `helper` is the helper app's path, to add it by
    /// hand. `failed`: the engine or its helper app didn't start.
    enum Permissions: Equatable { case given, missing(helper: String?), failed }

    /// The helper app around the executable the engine reports.
    private static func helper(_ found: Data) -> String? {
        guard let status = try? JSONSerialization.jsonObject(with: found) as? [String: Any],
              let executable = status["executable"] as? String else { return nil }
        let app = URL(filePath: executable).deletingLastPathComponent().deletingLastPathComponent().deletingLastPathComponent()
        return app.pathExtension == "app" ? app.path : nil
    }

    /// How to give them. The engine's guide says to drag the app in, which macOS 27.3 no longer takes (PermissionGuide).
    @MainActor static func permissionSteps(choosesApps: Bool = PermissionGuide.choosesApps()) -> String {
        guard choosesApps else {
            return tr("Turn on Jiuwen CUA under Accessibility and under Screen Recording. If it isn't in a list, drag it in from the guide, or copy its path here, click + under the list, press Shift-Command-G and paste. Then press Set up… again to check.",
                      "请在「辅助功能」和「屏幕录制」中都打开 Jiuwen CUA。如果列表里没有它，请从引导窗口拖入；或者在此复制路径，点击列表下方的 +，按 Shift-Command-G 并粘贴。然后再按一次「设置…」检查。")
        }
        return tr("This macOS takes no dragged app. Copy the path here. In Accessibility, click + under the System & App Protection Override list, press Shift-Command-G, paste, and click Open. Then click Choose Apps and add the apps Agent may use, each set to At Any Time. Add Jiuwen CUA under Screen Recording the same way, and press Set up… again to check.",
                  "此版本的 macOS 不支持拖入 App。请在此复制路径。在「辅助功能」中，点击「系统与App保护覆盖」列表下方的 +，按 Shift-Command-G，粘贴路径并点击“打开”。接着点击“选取App”，加入 Agent 可以使用的 App，并都设为“随时”。再用同样的方法把 Jiuwen CUA 加入「屏幕录制」，然后再按一次「设置…」检查。")
    }
}
