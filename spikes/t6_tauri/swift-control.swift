// AppKit comparison shell. Link the same native capture implementation as Tauri.
import AppKit

@_silgen_name("start_monitor") private func startMonitor()

let app = NSApplication.shared
app.setActivationPolicy(.regular)
let window = NSWindow(contentRect: NSRect(x: 0, y: 0, width: 420, height: 180),
                      styleMask: [.titled, .closable], backing: .buffered, defer: false)
window.title = "OpenVoice T6 Swift"
let label = NSTextField(wrappingLabelWithString: "Focus an empty editor. Hold right Option to record, then release to insert “OpenVoice test”.")
label.frame = NSRect(x: 20, y: 35, width: 380, height: 120)
window.contentView?.addSubview(label)
window.center()
window.makeKeyAndOrderFront(nil)
app.finishLaunching()
startMonitor()
app.run()
