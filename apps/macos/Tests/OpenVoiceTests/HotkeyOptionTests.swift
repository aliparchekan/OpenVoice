import AppKit
import Carbon.HIToolbox
import Testing
@testable import OpenVoice

@MainActor
struct HotkeyOptionTests {
    /// Keys saved before shortcuts existed still read back as the same modifier tap.
    @Test func aSavedModifierTapStillReads() {
        #expect(HotkeyOption(rawValue: "leftOption") == .leftOption)
        #expect(HotkeyOption.leftOption.rawValue == "leftOption")
        #expect(HotkeyOption.leftOption.isModifierTap)
        #expect(HotkeyOption.allCases.count == 8)
    }

    @Test func aShortcutIsSavedAndShownLikeOtherMacApps() throws {
        let shortcut = try #require(HotkeyOption.shortcut(keyCode: UInt16(kVK_Space), modifiers: [.option], key: "Space"))
        #expect(!shortcut.isModifierTap)
        #expect(HotkeyOption(rawValue: shortcut.rawValue) == shortcut)
        #expect(shortcut.displayName == "⌥Space")
        let three = try #require(HotkeyOption.shortcut(keyCode: UInt16(kVK_ANSI_D), modifiers: [.shift, .control], key: "D"))
        #expect(three.displayName == "⌃⇧D")
    }

    /// A key that would also stop typing it is refused: a plain letter, or Shift and a letter.
    @Test func aShortcutNeedsCommandOptionOrControlUnlessItIsAFunctionKey() {
        #expect(HotkeyOption.shortcut(keyCode: UInt16(kVK_ANSI_A), modifiers: [], key: "A") == nil)
        #expect(HotkeyOption.shortcut(keyCode: UInt16(kVK_ANSI_A), modifiers: [.shift], key: "A") == nil)
        #expect(HotkeyOption.shortcut(keyCode: UInt16(kVK_F5), modifiers: [], key: "F5") != nil)
        #expect(HotkeyOption.shortcut(keyCode: UInt16(kVK_ANSI_A), modifiers: [.command], key: "A") != nil)
    }

    @Test func aDamagedSavedValueIsIgnored() {
        #expect(HotkeyOption(rawValue: "shortcut:x") == nil)
        #expect(HotkeyOption(rawValue: "middleOption") == nil)
    }
}
