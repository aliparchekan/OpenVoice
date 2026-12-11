import AppKit
import os
import Carbon.HIToolbox

/// A hotkey: a tap of one modifier key on its own (`allCases`), seen through
/// `.flagsChanged`, which types nothing into the focused app; or a shortcut
/// such as ⌥Space, ⌃⇧D or F5, registered with the system (SystemHotkeys).
/// Saved as `rawValue`: a tap by its name, as before shortcuts existed, a
/// shortcut as "shortcut:<key code>:<modifier flags>:<key as shown>".
struct HotkeyOption: Hashable, Identifiable, RawRepresentable {
    let rawValue: String
    /// The modifier key of a tap, or the shortcut's key.
    let keyCode: UInt16
    let isModifierTap: Bool
    /// A shortcut's ⌃⌥⇧⌘, as NSEvent.ModifierFlags bits.
    private let modifierBits: UInt
    /// A shortcut's key as shown: "Space", "D", "F5".
    private let key: String

    var id: String { rawValue }

    private static let taps: [(name: String, keyCode: Int)] = [
        ("leftOption", kVK_Option), ("leftCommand", kVK_Command), ("leftControl", kVK_Control), ("leftShift", kVK_Shift),
        ("rightOption", kVK_RightOption), ("rightCommand", kVK_RightCommand), ("rightControl", kVK_RightControl),
        ("rightShift", kVK_RightShift),
    ]
    static let leftOption = HotkeyOption(rawValue: "leftOption")!
    static let leftCommand = HotkeyOption(rawValue: "leftCommand")!
    static let leftControl = HotkeyOption(rawValue: "leftControl")!
    static let rightOption = HotkeyOption(rawValue: "rightOption")!
    /// The modifier taps.
    static let allCases = taps.map { HotkeyOption(rawValue: $0.name)! }

    private init(rawValue: String, keyCode: UInt16, isModifierTap: Bool, modifierBits: UInt, key: String) {
        self.rawValue = rawValue
        self.keyCode = keyCode
        self.isModifierTap = isModifierTap
        self.modifierBits = modifierBits
        self.key = key
    }

    init?(rawValue: String) {
        if let tap = Self.taps.first(where: { $0.name == rawValue }) {
            self.init(rawValue: rawValue, keyCode: UInt16(tap.keyCode), isModifierTap: true, modifierBits: 0, key: "")
            return
        }
        let parts = rawValue.split(separator: ":", maxSplits: 3, omittingEmptySubsequences: false)
        guard parts.count == 4, parts[0] == "shortcut", let code = UInt16(parts[1]), let bits = UInt(parts[2]),
              !parts[3].isEmpty else { return nil }
        self.init(rawValue: rawValue, keyCode: code, isModifierTap: false, modifierBits: bits, key: String(parts[3]))
    }

    private static let functionKeys: Set<Int> = [kVK_F1, kVK_F2, kVK_F3, kVK_F4, kVK_F5, kVK_F6, kVK_F7, kVK_F8, kVK_F9,
                                                 kVK_F10, kVK_F11, kVK_F12, kVK_F13, kVK_F14, kVK_F15, kVK_F16, kVK_F17,
                                                 kVK_F18, kVK_F19, kVK_F20]

    /// A shortcut, or nil if it would take a key away from typing: it needs
    /// ⌘, ⌥ or ⌃, unless it is an F key.
    static func shortcut(keyCode: UInt16, modifiers: NSEvent.ModifierFlags, key: String) -> HotkeyOption? {
        let held = modifiers.intersection([.control, .option, .shift, .command])
        guard !held.isDisjoint(with: [.control, .option, .command]) || functionKeys.contains(Int(keyCode)) else { return nil }
        return HotkeyOption(rawValue: "shortcut:\(keyCode):\(held.rawValue):\(key)")
    }

    /// A key as a shortcut shows it.
    static func keyName(_ event: NSEvent) -> String {
        let named: [Int: String] = [kVK_Space: "Space", kVK_Return: "↩", kVK_Tab: "⇥", kVK_Delete: "⌫",
                                    kVK_ForwardDelete: "⌦", kVK_LeftArrow: "←", kVK_RightArrow: "→", kVK_UpArrow: "↑",
                                    kVK_DownArrow: "↓", kVK_Home: "↖", kVK_End: "↘", kVK_PageUp: "⇞", kVK_PageDown: "⇟"]
        if let name = named[Int(event.keyCode)] { return name }
        if let number = [kVK_F1, kVK_F2, kVK_F3, kVK_F4, kVK_F5, kVK_F6, kVK_F7, kVK_F8, kVK_F9, kVK_F10, kVK_F11, kVK_F12,
                         kVK_F13, kVK_F14, kVK_F15, kVK_F16, kVK_F17, kVK_F18, kVK_F19, kVK_F20]
            .firstIndex(of: Int(event.keyCode)) { return "F\(number + 1)" }
        let typed = event.characters(byApplyingModifiers: [])?.trimmingCharacters(in: .whitespacesAndNewlines).uppercased() ?? ""
        return typed.isEmpty ? "Key \(event.keyCode)" : typed
    }

    @MainActor var displayName: String {
        guard isModifierTap else {
            let modifiers = NSEvent.ModifierFlags(rawValue: modifierBits)
            let symbols = [(NSEvent.ModifierFlags.control, "⌃"), (.option, "⌥"), (.shift, "⇧"), (.command, "⌘")]
                .filter { modifiers.contains($0.0) }.map(\.1).joined()
            return symbols + key
        }
        switch rawValue {
        case "leftOption": return tr("Left Option (⌥)", "左 Option (⌥)")
        case "leftCommand": return tr("Left Command (⌘)", "左 Command (⌘)")
        case "leftControl": return tr("Left Control (⌃)", "左 Control (⌃)")
        case "leftShift": return tr("Left Shift (⇧)", "左 Shift (⇧)")
        case "rightOption": return tr("Right Option (⌥)", "右 Option (⌥)")
        case "rightCommand": return tr("Right Command (⌘)", "右 Command (⌘)")
        case "rightControl": return tr("Right Control (⌃)", "右 Control (⌃)")
        default: return tr("Right Shift (⇧)", "右 Shift (⇧)")
        }
    }

    /// A tap's modifier.
    var modifierFlag: NSEvent.ModifierFlags {
        switch rawValue {
        case "leftOption", "rightOption": return .option
        case "leftCommand", "rightCommand": return .command
        case "leftControl", "rightControl": return .control
        default: return .shift
        }
    }

    /// A shortcut's modifiers, as the system hotkey registry takes them.
    var carbonModifiers: UInt32 {
        let modifiers = NSEvent.ModifierFlags(rawValue: modifierBits)
        return [(NSEvent.ModifierFlags.command, cmdKey), (.option, optionKey), (.control, controlKey), (.shift, shiftKey)]
            .filter { modifiers.contains($0.0) }.reduce(0) { $0 | UInt32($1.1) }
    }
}

/// Shortcuts go through the system's hotkey registry: it needs no permission,
/// and the key doesn't also reach the app in front (⌥Space types no space).
@MainActor
private enum SystemHotkeys {
    private static var actions: [UInt32: () -> Void] = [:]
    private static var nextID: UInt32 = 1
    private static var installed = false

    static func register(_ option: HotkeyOption, action: @escaping () -> Void) -> (ref: EventHotKeyRef, id: UInt32)? {
        if !installed {
            installed = true
            var pressed = EventTypeSpec(eventClass: OSType(kEventClassKeyboard), eventKind: UInt32(kEventHotKeyPressed))
            InstallEventHandler(GetApplicationEventTarget(), { _, event, _ in
                var hotkey = EventHotKeyID()
                GetEventParameter(event, EventParamName(kEventParamDirectObject), EventParamType(typeEventHotKeyID), nil,
                                  MemoryLayout<EventHotKeyID>.size, nil, &hotkey)
                // The application event target is handled on the main thread.
                MainActor.assumeIsolated { SystemHotkeys.actions[hotkey.id]?() }
                return noErr
            }, 1, &pressed, nil, nil)
        }
        let id = nextID
        nextID += 1
        var ref: EventHotKeyRef?
        let status = RegisterEventHotKey(UInt32(option.keyCode), option.carbonModifiers,
                                         EventHotKeyID(signature: OSType(0x4F56_484B), id: id),  // "OVHK"
                                         GetApplicationEventTarget(), 0, &ref)
        guard status == noErr, let ref else { return nil }
        actions[id] = action
        return (ref, id)
    }

    static func unregister(_ ref: EventHotKeyRef, id: UInt32) {
        UnregisterEventHotKey(ref)
        actions[id] = nil
    }
}

/// Calls `onTap` when the hotkey is pressed: a shortcut through the system's
/// hotkey registry; a modifier when it is tapped on its own, in any app:
/// pressed and released within half a second, with no other key, modifier
/// or click in between. So ⌥2 (™), ⌥-click or ⌘C, which use the same key,
/// don't count. A modifier's own presses arrive without any permission, but
/// other apps' key-downs only with Input Monitoring, and without it silently
/// none: so on release it also asks the system when a key or button last went
/// down, which needs no permission, and a tap is only a release with none since
/// the press.
@MainActor
final class HotkeyMonitor {
    /// Held longer than this, it is a hold, not a tap.
    nonisolated private static let maxTapDuration: TimeInterval = 0.5

    /// While Settings records a new hotkey, pressing one doesn't start dictation.
    static var suspended = false

    private let option: HotkeyOption
    private let onTap: () -> Void
    private var shortcut: (ref: EventHotKeyRef, id: UInt32)?
    /// When the key went down, while nothing else has happened since.
    private var pressedAt: TimeInterval?
    private var monitors: [Any] = []

    init(option: HotkeyOption, onTap: @escaping () -> Void) {
        self.option = option
        self.onTap = onTap
        guard option.isModifierTap else {
            shortcut = SystemHotkeys.register(option) { if !Self.suspended { onTap() } }
            if shortcut == nil { Logger(subsystem: "dev.openvoice.app", category: "hotkeys").error("Couldn't register \(option.rawValue, privacy: .public)") }
            return
        }
        // AppKit calls monitors on the main thread. The global ones see other apps' events; the local ones,
        // OpenVoice's own, so the hotkey also works while Settings or the Agent window is in front.
        let others: NSEvent.EventTypeMask = [.keyDown, .leftMouseDown, .rightMouseDown, .otherMouseDown, .scrollWheel]
        let flags: (NSEvent) -> Void = { [weak self] event in MainActor.assumeIsolated { self?.handleFlags(event) } }
        // Any key or click while the modifier is down makes it a shortcut.
        let other: (NSEvent) -> Void = { [weak self] _ in MainActor.assumeIsolated { self?.pressedAt = nil } }
        monitors = [NSEvent.addGlobalMonitorForEvents(matching: .flagsChanged, handler: flags),
                    NSEvent.addGlobalMonitorForEvents(matching: others, handler: other),
                    NSEvent.addLocalMonitorForEvents(matching: .flagsChanged) { flags($0); return $0 },
                    NSEvent.addLocalMonitorForEvents(matching: others) { other($0); return $0 }].compactMap { $0 }
    }

    func invalidate() {
        monitors.forEach(NSEvent.removeMonitor)
        monitors = []
        if let shortcut { SystemHotkeys.unregister(shortcut.ref, id: shortcut.id) }
        shortcut = nil
    }

    private func handleFlags(_ event: NSEvent) {
        guard event.keyCode == option.keyCode else {
            pressedAt = nil  // another modifier: a combination such as ⌥⇧
            return
        }
        let held = event.modifierFlags.intersection([.shift, .control, .option, .command])
        if held.contains(option.modifierFlag) {
            // Down: a tap only if no other modifier is already held.
            pressedAt = held == option.modifierFlag ? event.timestamp : nil
        } else if let pressedAt {
            self.pressedAt = nil
            let held = event.timestamp - pressedAt
            if !Self.suspended, Self.isTap(heldFor: held, sinceOtherInput: Self.secondsSinceOtherInput()) { onTap() }
        }
    }

    /// A tap: released soon enough, and nothing else pressed while held.
    nonisolated static func isTap(heldFor held: TimeInterval, sinceOtherInput: TimeInterval) -> Bool {
        held <= maxTapDuration && sinceOtherInput > held
    }

    /// Seconds since a key (not a modifier: those are flagsChanged) or mouse
    /// button last went down anywhere, or the wheel turned.
    private static func secondsSinceOtherInput() -> TimeInterval {
        let types: [CGEventType] = [.keyDown, .leftMouseDown, .rightMouseDown, .otherMouseDown, .scrollWheel]
        return types.map { CGEventSource.secondsSinceLastEventType(.combinedSessionState, eventType: $0) }.min() ?? .infinity
    }
}

/// Calls `onPress` when Esc goes down, whichever app is focused. It only
/// observes: Esc still reaches the focused app.
@MainActor
final class EscapeKeyMonitor {
    private let onPress: () -> Void
    private var monitors: [Any] = []

    init(onPress: @escaping () -> Void) {
        self.onPress = onPress
        // The global monitor sees other apps' events; the local one, OpenVoice's own.
        if let global = NSEvent.addGlobalMonitorForEvents(matching: .keyDown, handler: { [weak self] event in
            MainActor.assumeIsolated { self?.handle(event) }
        }) {
            monitors.append(global)
        }
        if let local = NSEvent.addLocalMonitorForEvents(matching: .keyDown, handler: { [weak self] event in
            MainActor.assumeIsolated { self?.handle(event) }
            return event
        }) {
            monitors.append(local)
        }
    }

    func invalidate() {
        monitors.forEach(NSEvent.removeMonitor)
        monitors = []
    }

    private func handle(_ event: NSEvent) {
        if event.keyCode == UInt16(kVK_Escape) && !event.isARepeat { onPress() }
    }
}
