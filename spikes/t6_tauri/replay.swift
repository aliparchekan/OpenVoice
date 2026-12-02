// Run with the disposable editor focused. Exercise the live global monitor.
import AppKit
import ApplicationServices

guard CommandLine.arguments.count == 2, let app = NSWorkspace.shared.frontmostApplication,
      app.bundleIdentifier == CommandLine.arguments[1], AXIsProcessTrusted() else {
    fatalError("Focus the specified test application and grant Accessibility")
}
let pid = app.processIdentifier
let source = CGEventSource(stateID: .hidSystemState)
for down in [true, false] {
    guard NSWorkspace.shared.frontmostApplication?.processIdentifier == pid || !down,
          let event = CGEvent(keyboardEventSource: source, virtualKey: 61, keyDown: down) else {
        fatalError("Cannot generate modifier event")
    }
    event.type = .flagsChanged
    event.flags = down ? CGEventFlags(rawValue: CGEventFlags.maskAlternate.rawValue | 0x40) : []
    event.post(tap: .cghidEventTap)
    if down { Thread.sleep(forTimeInterval: 1.5) }
}
