import AVFoundation
import AppKit
import ApplicationServices
import CoreGraphics

/// The three permissions OpenVoice needs, as macOS reports them now. Nothing
/// tells an app when one changes, so they are read again when the app
/// becomes active, when the menu opens, and every 2 s while one is missing:
/// the microphone and Accessibility, granted in System Settings, work without
/// a relaunch. Input Monitoring needs one (reopen()).
@MainActor
final class Permissions: ObservableObject {
    static let shared = Permissions()

    /// Microphone: streaming your voice to the host.
    @Published private(set) var microphone = false
    /// Input Monitoring: seeing the hotkey while another app is focused.
    @Published private(set) var inputMonitoring = false
    /// Accessibility: pasting at the cursor (posting ⌘V into other apps).
    @Published private(set) var accessibility = false

    var allGranted: Bool { microphone && inputMonitoring && accessibility }

    /// The missing ones' names, for the menu's warning.
    var missing: [String] {
        [(microphone, tr("Microphone", "麦克风")), (inputMonitoring, tr("Input Monitoring", "输入监控")),
         (accessibility, tr("Accessibility", "辅助功能"))].filter { !$0.0 }.map(\.1)
    }

    private init() {
        refresh()
        NotificationCenter.default.addObserver(forName: NSApplication.didBecomeActiveNotification, object: nil,
                                               queue: .main) { _ in
            MainActor.assumeIsolated { Permissions.shared.refresh() }
        }
        Task { [weak self] in
            while let self {
                try? await Task.sleep(for: .seconds(2))
                if !allGranted { refresh() }
            }
        }
    }

    func refresh() {
        // Assigned only when changed: subscribers see each change once.
        let microphone = AVCaptureDevice.authorizationStatus(for: .audio) == .authorized
        if microphone != self.microphone { self.microphone = microphone }
        let inputMonitoring = CGPreflightListenEventAccess()
        if inputMonitoring != self.inputMonitoring { self.inputMonitoring = inputMonitoring }
        let accessibility = AXIsProcessTrusted()
        if accessibility != self.accessibility { self.accessibility = accessibility }
    }

    /// The system prompt the first time; once answered, macOS won't ask
    /// again, so after that this opens the setting instead.
    func requestMicrophone() {
        guard AVCaptureDevice.authorizationStatus(for: .audio) == .notDetermined else {
            return openSettings("Privacy_Microphone")
        }
        Task {
            _ = await AVCaptureDevice.requestAccess(for: .audio)
            refresh()
        }
    }

    /// Unlike Microphone and Accessibility, macOS doesn't reliably show a
    /// system prompt for this one — the first call can silently add OpenVoice
    /// to the (unchecked) list with no visible feedback at all. So every
    /// call, first or not, also opens the setting itself and shows the drag
    /// helper: one click always gets you where you need to be.
    func requestInputMonitoring() {
        if firstRequest("inputMonitoring") {
            _ = CGRequestListenEventAccess()
        }
        openSettings("Privacy_ListenEvent")
        DragHelper.show(.inputMonitoring, granted: \.inputMonitoring)
    }

    /// Whether the user has been sent to grant Input Monitoring. macOS applies
    /// that grant only to a new process: while this one runs, it stays missing.
    var inputMonitoringRequested: Bool { UserDefaults.standard.bool(forKey: "requested.inputMonitoring") }

    /// Quits and opens OpenVoice again, so a newly granted Input Monitoring
    /// applies. The new instance opens once this one has exited.
    func reopen() {
        let script = "while kill -0 \(getpid()) 2>/dev/null; do sleep 0.2; done; open \"$0\""
        let process = Process()
        process.executableURL = URL(fileURLWithPath: "/bin/sh")
        process.arguments = ["-c", script, Bundle.main.bundlePath]
        try? process.run()
        NSApp.terminate(nil)
    }

    /// macOS's own prompt (with its "Open System Settings" button) isn't
    /// reliably shown every time either, so — as with Input Monitoring —
    /// every call also opens the setting directly and shows the drag
    /// helper, instead of making the user click a second time.
    func requestAccessibility() {
        if firstRequest("accessibility") {
            // kAXTrustedCheckOptionPrompt's value; the C global itself is a
            // mutable var, which Swift 6 won't read from concurrent code.
            _ = AXIsProcessTrustedWithOptions(["AXTrustedCheckOptionPrompt": true] as CFDictionary)
        }
        openSettings("Privacy_Accessibility")
        DragHelper.show(.accessibility, granted: \.accessibility)
    }

    /// Opens the Accessibility list to add `app` to the ones OpenVoice may control (Choose Apps, macOS 27.3).
    func addApp(_ app: String) {
        openSettings("Privacy_Accessibility")
        DragHelper.showAdding(app)
    }

    /// True the first time it is called for `permission`, ever.
    private func firstRequest(_ permission: String) -> Bool {
        let key = "requested." + permission
        defer { UserDefaults.standard.set(true, forKey: key) }
        return !UserDefaults.standard.bool(forKey: key)
    }

    private func openSettings(_ pane: String) {
        if let url = URL(string: "x-apple.systempreferences:com.apple.preference.security?\(pane)") {
            NSWorkspace.shared.open(url)
        }
    }
}
