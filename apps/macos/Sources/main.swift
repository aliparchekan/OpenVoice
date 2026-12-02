import AppKit
import AVFoundation
import ApplicationServices

// OpenVoice for macOS (T8 MVP): hold right Option, speak, release; the gateway's text is inserted at the cursor.
// Settings (defaults write org.openvoice.mac <key> <value>): gatewayURL, gatewayToken, insertMode (paste|type).

let defaults = UserDefaults.standard
defaults.register(defaults: ["gatewayURL": "http://127.0.0.1:8765", "insertMode": "paste"])

func log(_ s: String) { FileHandle.standardError.write(Data("[openvoice] \(s)\n".utf8)) }

final class App: NSObject, NSApplicationDelegate {
    private let recorder = Recorder()
    private var status: NSStatusItem!
    private var stateItem: NSMenuItem!
    private var retryItem: NSMenuItem!
    private var modeItem: NSMenuItem!
    private var monitors: [Any] = []
    private var target: NSRunningApplication?
    private var startedAt = Date()
    private var lastAudio: (wav: Data, target: NSRunningApplication?)?  // kept until a later recording succeeds

    private var gateway: Gateway {
        Gateway(baseURL: URL(string: defaults.string(forKey: "gatewayURL")!)!, token: defaults.string(forKey: "gatewayToken"))
    }
    private var mode: InsertMode { InsertMode(rawValue: defaults.string(forKey: "insertMode") ?? "") ?? .paste }

    func applicationDidFinishLaunching(_ note: Notification) {
        status = NSStatusBar.system.statusItem(withLength: NSStatusItem.variableLength)
        let menu = NSMenu()
        stateItem = menu.addItem(withTitle: "Hold right Option to dictate", action: nil, keyEquivalent: "")
        retryItem = menu.addItem(withTitle: "Retry last recording", action: #selector(retry), keyEquivalent: "")
        retryItem.isEnabled = false
        modeItem = menu.addItem(withTitle: "", action: #selector(toggleMode), keyEquivalent: "")
        menu.addItem(.separator())
        menu.addItem(withTitle: "Quit OpenVoice", action: #selector(NSApplication.terminate(_:)), keyEquivalent: "q")
        menu.autoenablesItems = false
        status.menu = menu
        setState("idle", "Hold right Option to dictate")
        updateModeTitle()
        checkPermissions()
        let handler: (NSEvent) -> Void = { [weak self] in self?.flagsChanged($0) }
        monitors.append(NSEvent.addGlobalMonitorForEvents(matching: .flagsChanged, handler: handler) as Any)
        monitors.append(NSEvent.addLocalMonitorForEvents(matching: .flagsChanged) { handler($0); return $0 } as Any)
    }

    private func checkPermissions() {
        if !AXIsProcessTrustedWithOptions([kAXTrustedCheckOptionPrompt.takeUnretainedValue() as String: true] as CFDictionary) {
            log("Accessibility not granted yet: System Settings > Privacy & Security > Accessibility")
        }
        if AVCaptureDevice.authorizationStatus(for: .audio) == .notDetermined {
            AVCaptureDevice.requestAccess(for: .audio) { log("microphone granted=\($0)") }
        }
    }

    private func setState(_ symbol: String, _ text: String) {
        let names = ["idle": "mic", "recording": "mic.fill", "working": "ellipsis.circle", "error": "exclamationmark.triangle"]
        status.button?.image = NSImage(systemSymbolName: names[symbol] ?? "mic", accessibilityDescription: text)
        stateItem.title = text
    }

    private func flagsChanged(_ e: NSEvent) {
        guard e.keyCode == 61 else { return }  // kVK_RightOption
        let down = e.modifierFlags.rawValue & 0x40 != 0  // NX_DEVICERALTKEYMASK: right Option only
        if down, !recorder.isRecording { begin() } else if !down, recorder.isRecording { end() }
    }

    private func begin() {
        guard AXIsProcessTrusted(), AVCaptureDevice.authorizationStatus(for: .audio) == .authorized else {
            setState("error", "Grant Microphone and Accessibility, then try again"); checkPermissions(); return
        }
        target = NSWorkspace.shared.frontmostApplication
        do { try recorder.start() } catch { setState("error", "\(error)"); return }
        startedAt = Date()
        setState("recording", "Listening… release right Option to finish")
    }

    private func end() {
        let wav = recorder.stop()
        guard Date().timeIntervalSince(startedAt) >= 0.3 else { setState("idle", "Too short, hold right Option while you speak"); return }
        send(wav, to: target)
    }

    private func send(_ wav: Data, to app: NSRunningApplication?) {
        lastAudio = (wav, app)
        retryItem.isEnabled = false
        setState("working", "Transcribing…")
        var context: [String: Any] = [:]
        if let id = app?.bundleIdentifier { context["app_id"] = id }
        if let name = app?.localizedName { context["app_name"] = name }
        let options: [String: Any] = ["request_id": UUID().uuidString, "mode": "polish", "context": context]
        Task { @MainActor in
            do {
                let result = try await gateway.dictate(wav: wav, options: options)
                lastAudio = nil
                guard let app, NSWorkspace.shared.frontmostApplication?.processIdentifier == app.processIdentifier else {
                    // Focus moved: don't type into the wrong app. Leave the text on the clipboard instead.
                    NSPasteboard.general.clearContents(); NSPasteboard.general.setString(result.text, forType: .string)
                    setState("idle", "App changed: text copied to the clipboard"); return
                }
                Inserter.insert(result.text, into: app.processIdentifier, mode: mode)
                setState("idle", result.warnings.isEmpty ? "Inserted" : "Inserted (\(result.warnings.joined(separator: ", ")))")
            } catch {
                retryItem.isEnabled = true  // the recording is kept: never lose what was said
                setState("error", "Failed: \(error). Recording kept, use Retry")
                log("dictate failed: \(error)")
            }
        }
    }

    @objc private func retry() { if let last = lastAudio { send(last.wav, to: last.target) } }

    @objc private func toggleMode() {
        defaults.set(mode == .paste ? InsertMode.type.rawValue : InsertMode.paste.rawValue, forKey: "insertMode")
        updateModeTitle()
    }

    private func updateModeTitle() { modeItem.title = "Insert by: \(mode == .paste ? "paste (switch to typing)" : "typing (switch to paste)")" }
}

// Command-line modes for tests; the app itself takes no arguments.
let args = CommandLine.arguments
if args.count > 1 {
    switch args[1] {
    case "--self-test":
        precondition(Inserter.chunks("").isEmpty)
        precondition(Inserter.chunks(String(repeating: "a", count: 45)).map(\.utf16.count) == [20, 20, 5])
        let mixed = "我们明天 meeting 改到三点半 👍🏽 OK"
        precondition(Inserter.chunks(mixed).joined() == mixed && Inserter.chunks(mixed).allSatisfy { $0.utf16.count <= 20 })
        precondition(Inserter.chunks(String(repeating: "👍🏽", count: 9)).allSatisfy { $0.utf16.count <= 20 && $0.count > 0 })
        let wav = Recorder.wav(pcm16: Data(count: 32000), sampleRate: 16000)
        precondition(wav.count == 44 + 32000 && wav.prefix(4) == Data("RIFF".utf8) && wav[8..<16] == Data("WAVEfmt ".utf8))
        let body = Gateway.multipart(boundary: "b", wav: Data([1, 2]), options: Data("{}".utf8))
        precondition(String(decoding: body, as: UTF8.self).contains("name=\"audio\"; filename=\"audio.wav\""))
        print("self-test passed")
    case "--insert-test" where args.count == 4:
        // Focus the target app within 3 s; then the text is inserted with the given mode.
        sleep(3)
        guard AXIsProcessTrusted(), let app = NSWorkspace.shared.frontmostApplication else { print("not trusted or no app"); exit(1) }
        Inserter.insert(args[3], into: app.processIdentifier, mode: InsertMode(rawValue: args[2]) ?? .paste)
        RunLoop.main.run(until: Date().addingTimeInterval(1))
        print("inserted into \(app.bundleIdentifier ?? "?")")
    case "--dictate-file" where args.count == 3:
        let wav = try! Data(contentsOf: URL(fileURLWithPath: args[2]))
        let g = Gateway(baseURL: URL(string: defaults.string(forKey: "gatewayURL")!)!, token: defaults.string(forKey: "gatewayToken"))
        let done = DispatchSemaphore(value: 0)
        Task { do { let r = try await g.dictate(wav: wav, options: ["mode": "polish"]); print(r.text) } catch { print("error: \(error)") }; done.signal() }
        done.wait()
    default:
        print("usage: OpenVoice [--self-test | --insert-test paste|type TEXT | --dictate-file FILE.wav]"); exit(2)
    }
    exit(0)
}

let app = NSApplication.shared
let delegate = App()
app.delegate = delegate
app.setActivationPolicy(.accessory)
app.run()
