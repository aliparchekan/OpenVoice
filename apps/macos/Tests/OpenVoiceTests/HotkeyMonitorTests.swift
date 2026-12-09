import Testing
@testable import OpenVoice

struct HotkeyMonitorTests {
    @Test func onlyAShortPressWithNothingElseIsATap() {
        // Pressed for 0.2 s; the last other key went down 5 s ago: a tap.
        #expect(HotkeyMonitor.isTap(heldFor: 0.2, sinceOtherInput: 5))
        // ⌘C: C went down 0.1 s ago, while ⌘ was held for 0.2 s.
        #expect(!HotkeyMonitor.isTap(heldFor: 0.2, sinceOtherInput: 0.1))
        // Held too long.
        #expect(!HotkeyMonitor.isTap(heldFor: 0.8, sinceOtherInput: 5))
    }
}

struct TextInjectorTests {
    @Test func finderGetsAPasteOnlyInATextField() {
        // The desktop or a Finder window: Finder would save the text as a clipping file.
        #expect(!TextInjector.pastes(into: "com.apple.finder", focusedRole: nil))
        #expect(!TextInjector.pastes(into: "com.apple.finder", focusedRole: "AXList"))
        // Renaming a file, or Finder's search field.
        #expect(TextInjector.pastes(into: "com.apple.finder", focusedRole: "AXTextField"))
        // Any other app, whatever it reports (many editors report nothing useful).
        #expect(TextInjector.pastes(into: "com.apple.TextEdit", focusedRole: "AXTextArea"))
        #expect(TextInjector.pastes(into: "com.microsoft.VSCode", focusedRole: nil))
        #expect(TextInjector.pastes(into: nil, focusedRole: nil))
    }
}
