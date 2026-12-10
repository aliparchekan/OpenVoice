import AppKit
import Carbon.HIToolbox

/// The modifier keys a hotkey can be. Only modifiers: they are seen through
/// `.flagsChanged`, which needs no key-down of its own, and a tap on one
/// types nothing into the focused app.
enum HotkeyOption: String, CaseIterable, Identifiable {
    case leftOption, leftCommand, leftControl, leftShift
    case rightOption, rightCommand, rightControl, rightShift

    var id: String { rawValue }

    @MainActor var displayName: String {
        switch self {
        case .leftOption: return tr("Left Option (⌥)", "左 Option (⌥)")
        case .leftCommand: return tr("Left Command (⌘)", "左 Command (⌘)")
        case .leftControl: return tr("Left Control (⌃)", "左 Control (⌃)")
        case .leftShift: return tr("Left Shift (⇧)", "左 Shift (⇧)")
        case .rightOption: return tr("Right Option (⌥)", "右 Option (⌥)")
        case .rightCommand: return tr("Right Command (⌘)", "右 Command (⌘)")
        case .rightControl: return tr("Right Control (⌃)", "右 Control (⌃)")
        case .rightShift: return tr("Right Shift (⇧)", "右 Shift (⇧)")
        }
    }

    var keyCode: UInt16 {
        switch self {
        case .leftOption: return UInt16(kVK_Option)
        case .leftCommand: return UInt16(kVK_Command)
        case .leftControl: return UInt16(kVK_Control)
        case .leftShift: return UInt16(kVK_Shift)
        case .rightOption: return UInt16(kVK_RightOption)
        case .rightCommand: return UInt16(kVK_RightCommand)
        case .rightControl: return UInt16(kVK_RightControl)
        case .rightShift: return UInt16(kVK_RightShift)
        }
    }

    var modifierFlag: NSEvent.ModifierFlags {
        switch self {
        case .leftOption, .rightOption: return .option
        case .leftCommand, .rightCommand: return .command
        case .leftControl, .rightControl: return .control
        case .leftShift, .rightShift: return .shift
        }
    }
}

/// Calls `onTap` when the modifier key is tapped on its own, in any app:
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

    private let option: HotkeyOption
    private let onTap: () -> Void
    /// The key held on its own past a tap (`start`), then let go (`end`),
    /// or another key, click or modifier while held (`cancel`).
    private let onHold: (Hold) -> Void
    /// When the key went down, while nothing else has happened since.
    private var pressedAt: TimeInterval?
    private var holdTimer: Task<Void, Never>?
    private var holding = false
    private var monitors: [Any] = []

    init(option: HotkeyOption, onTap: @escaping () -> Void, onHold: @escaping (Hold) -> Void = { _ in }) {
        self.option = option
        self.onTap = onTap
        self.onHold = onHold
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
                if Self.isTap(heldFor: held, sinceOtherInput: Self.secondsSinceOtherInput()) { onTap() }
            }
        }
    }

    /// Past a tap's length, still down and nothing else pressed: a hold.
    private func waitForHold(_ pressedAt: TimeInterval) {
        holdTimer?.cancel()
        holdTimer = Task { [weak self] in
            try? await Task.sleep(for: .seconds(Self.maxTapDuration))
            guard !Task.isCancelled, let self, self.pressedAt == pressedAt,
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
        if event.keyCode == UInt16(kVK_Escape) && !event.isARepeat { onPress() }
    }
}
