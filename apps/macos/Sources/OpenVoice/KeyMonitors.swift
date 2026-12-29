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

    // The key's name depends on the keyboard layout, so it isn't part of which hotkey this is.
    static func == (a: HotkeyOption, b: HotkeyOption) -> Bool {
        a.keyCode == b.keyCode && a.isModifierTap == b.isModifierTap && a.modifierBits == b.modifierBits
    }

    func hash(into hasher: inout Hasher) {
        hasher.combine(keyCode)
        hasher.combine(isModifierTap)
        hasher.combine(modifierBits)
    }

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

    /// ⌘C, ⌘V and other commands every app uses: Settings asks for a second press before taking one.
    var isStandardCommand: Bool {
        let command = NSEvent.ModifierFlags.command.rawValue
        let commandKeys = [kVK_ANSI_A, kVK_ANSI_C, kVK_ANSI_V, kVK_ANSI_X, kVK_ANSI_Z, kVK_ANSI_S, kVK_ANSI_Q, kVK_ANSI_W,
                           kVK_ANSI_N, kVK_ANSI_O, kVK_ANSI_P, kVK_ANSI_F, kVK_ANSI_H, kVK_ANSI_M, kVK_ANSI_T]
        return !isModifierTap && ((modifierBits == command && commandKeys.contains(Int(keyCode)))
            || (modifierBits == command | NSEvent.ModifierFlags.shift.rawValue && keyCode == UInt16(kVK_ANSI_Z)))
    }

    /// Whether one of `shortcuts` (macOS's own, `systemShortcuts()`) is this shortcut.
    func isTaken(by shortcuts: [(keyCode: Int, carbonModifiers: UInt32)]) -> Bool {
        let mask = UInt32(cmdKey | optionKey | controlKey | shiftKey)
        return !isModifierTap && shortcuts.contains { $0.keyCode == Int(keyCode) && $0.carbonModifiers & mask == carbonModifiers }
    }

    /// The shortcuts macOS has turned on (System Settings → Keyboard → Keyboard Shortcuts). The system hotkey
    /// registry accepts these for any app, though macOS keeps them: ⌘Space still opens Spotlight.
    static func systemShortcuts() -> [(keyCode: Int, carbonModifiers: UInt32)] {
        var list: Unmanaged<CFArray>?
        guard CopySymbolicHotKeys(&list) == noErr, let shortcuts = list?.takeRetainedValue() as? [[String: Any]] else { return [] }
        return shortcuts.compactMap { shortcut in
            guard shortcut[kHISymbolicHotKeyEnabled as String] as? Bool == true,
                  let code = shortcut[kHISymbolicHotKeyCode as String] as? Int,
                  let modifiers = shortcut[kHISymbolicHotKeyModifiers as String] as? Int else { return nil }
            return (code, UInt32(truncatingIfNeeded: modifiers))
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

    enum Hold { case start, end, cancel }

    /// While Settings records a new hotkey (HotkeyRecorder), pressing one doesn't start dictation.
    static var suspended = false

    private let option: HotkeyOption
    private let onTap: () -> Void
    /// The key held on its own past a tap (`start`), then let go (`end`),
    /// or another key, click or modifier while held (`cancel`).
    private let onHold: (Hold) -> Void
    private var shortcut: (ref: EventHotKeyRef, id: UInt32)?
    /// When the key went down, while nothing else has happened since.
    private var pressedAt: TimeInterval?
    private var holdTimer: Task<Void, Never>?
    private var holding = false
    private var monitors: [Any] = []

    init(option: HotkeyOption, onTap: @escaping () -> Void, onHold: @escaping (Hold) -> Void = { _ in }) {
        self.option = option
        self.onTap = onTap
        self.onHold = onHold
        guard option.isModifierTap else {
            // While recording, the system takes the key before the recorder sees it: hand it over.
            shortcut = SystemHotkeys.register(option) { Self.suspended ? HotkeyRecorder.shared.heard(option) : onTap() }
            if shortcut == nil {
                Logger(subsystem: "dev.openvoice.app", category: "hotkeys").error("Couldn't register \(option.rawValue, privacy: .public)")
                HotkeyRecorder.shared.unavailable.insert(option)
            }
            return
        }
        // AppKit calls monitors on the main thread. The global ones see other apps' events; the local ones,
        // OpenVoice's own, so the hotkey also works while Settings or the Agent window is in front.
        let others: NSEvent.EventTypeMask = [.keyDown, .leftMouseDown, .rightMouseDown, .otherMouseDown, .scrollWheel]
        let flags: (NSEvent) -> Void = { [weak self] event in MainActor.assumeIsolated { self?.handleFlags(event) } }
        // Any key or click while the modifier is down makes it a shortcut.
        let other: (NSEvent) -> Void = { [weak self] _ in MainActor.assumeIsolated { self?.interrupted() } }
        monitors = [NSEvent.addGlobalMonitorForEvents(matching: .flagsChanged, handler: flags),
                    NSEvent.addGlobalMonitorForEvents(matching: others, handler: other),
                    NSEvent.addLocalMonitorForEvents(matching: .flagsChanged) { flags($0); return $0 },
                    NSEvent.addLocalMonitorForEvents(matching: others) { other($0); return $0 }].compactMap { $0 }
    }

    func invalidate() {
        holdTimer?.cancel()
        monitors.forEach(NSEvent.removeMonitor)
        monitors = []
        if let shortcut { SystemHotkeys.unregister(shortcut.ref, id: shortcut.id) }
        shortcut = nil
    }

    private func handleFlags(_ event: NSEvent) {
        guard event.keyCode == option.keyCode else {
            interrupted()  // another modifier: a combination such as ⌥⇧
            return
        }
        let held = event.modifierFlags.intersection([.shift, .control, .option, .command])
        if held.contains(option.modifierFlag) {
            // Down: a tap only if no other modifier is already held.
            pressedAt = held == option.modifierFlag ? event.timestamp : nil
            if let pressedAt { waitForHold(pressedAt) }
        } else {
            holdTimer?.cancel()
            if holding {
                holding = false
                pressedAt = nil
                onHold(.end)
            } else if let pressedAt {
                self.pressedAt = nil
                let held = event.timestamp - pressedAt
                if !Self.suspended, Self.isTap(heldFor: held, sinceOtherInput: Self.secondsSinceOtherInput()) { onTap() }
            }
        }
    }

    /// Past a tap's length, still down and nothing else pressed: a hold.
    private func waitForHold(_ pressedAt: TimeInterval) {
        holdTimer?.cancel()
        holdTimer = Task { [weak self] in
            try? await Task.sleep(for: .seconds(Self.maxTapDuration))
            guard !Task.isCancelled, let self, self.pressedAt == pressedAt, !Self.suspended,
                  Self.secondsSinceOtherInput() > Self.maxTapDuration else { return }
            self.holding = true
            self.onHold(.start)
            self.watchRelease()
        }
    }

    /// A key-up can be missed (secure input, a switch of user): while held,
    /// the key's state is also checked each half second, so a session doesn't
    /// run on after the key is up.
    private func watchRelease() {
        let flag = option.modifierFlag
        holdTimer = Task { [weak self] in
            await Self.waitForRelease(every: .milliseconds(500)) {
                NSEvent.ModifierFlags(rawValue: UInt(CGEventSource.flagsState(.combinedSessionState).rawValue)).contains(flag)
            }
            guard !Task.isCancelled, let self, self.holding else { return }
            self.holding = false
            self.pressedAt = nil
            self.onHold(.end)
        }
    }

    /// Returns once `isDown` says the key is up, or when cancelled.
    static func waitForRelease(every: Duration, isDown: () -> Bool) async {
        while !Task.isCancelled, isDown() {
            try? await Task.sleep(for: every)
        }
    }

    /// Any key or click while the modifier is down makes it a shortcut.
    private func interrupted() {
        pressedAt = nil
        holdTimer?.cancel()
        if holding {
            holding = false
            onHold(.cancel)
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
        let pid = event.cgEvent?.getIntegerValueField(.eventSourceUnixProcessID) ?? 0
        if Self.counts(keyCode: event.keyCode, isARepeat: event.isARepeat, sourcePID: pid) { onPress() }
    }

    /// A first press of Esc from the keyboard. An event a program posted (the computer-use agent pressing Esc in an
    /// app) carries that program's pid; one from the keyboard carries 0.
    nonisolated static func counts(keyCode: UInt16, isARepeat: Bool, sourcePID: Int64) -> Bool {
        keyCode == UInt16(kVK_Escape) && !isARepeat && sourcePID == 0
    }
}
