import AppKit
import SwiftUI

/// Labs: talking with Agent. Like Agent mode it has a window of its own that
/// floats over every app and keeps the conversation of this run; unlike it,
/// the answers are spoken and the user can talk over them. One talk is one
/// `/v1/listen` session with `talk` on, open until End.
@MainActor
final class TalkChat: NSObject, ObservableObject, NSWindowDelegate {
    static let shared = TalkChat()

    @Published private(set) var transcript = TalkTranscript()
    /// When this talk began; nil while there is none.
    @Published private(set) var began: Date?
    @Published var muted = false { didSet { audio?.muted = muted } }
    var isLive: Bool { began != nil }
    /// The microphone and the voice, for the moving mark.
    private(set) var audio: TalkAudio?

    private var session: HostListenSession?
    /// Changes whenever a talk starts or ends, so late events of an ended one do nothing.
    private var talkID = 0
    /// Earlier exchanges of this run, so a new talk can follow up on them.
    private var exchanges: [AgentTurn] = []
    /// The latest answer. It comes again when the user went on after a pause, so it is kept once the next one begins.
    private var latest: (n: Int, turn: AgentTurn)?
    private var window: NSWindow?

    var visibleWindow: NSWindow? { window?.isVisible == true ? window : nil }

    /// Why a talk can't start now, or nil.
    var problem: String? {
        let supervisor = HostSupervisor.shared
        guard supervisor.hostIsUsable else {
            return supervisor.state == .starting
                ? tr("The host is still starting; try again in a moment.", "主机还在启动，请稍后再试。")
                : tr("The host isn't running: see Settings → Host.", "主机没有运行：见「设置 → 主机」。")
        }
        if supervisor.sessionRunning, !isLive { return tr("Stop the dictation or Agent session first.", "请先停止听写或 Agent 会话。") }
        // The models the app runs; a host started by hand has its own.
        if supervisor.state == .running {
            if let missing = HostSupervisor.missingForTalk {
                return tr("Talking needs \(missing), which isn't on this Mac yet. Choose it in the Model tab to download it; you can switch back afterwards.",
                          "对话需要 \(missing)，本机还没有。请在「模型」标签页选择并下载它，之后可以换回原来的模型。")
            }
            if let wait = supervisor.wait(for: [.asr, .llm, .voice].filter { $0 != .asr || !supervisor.carrying }) {
                return DictationController.describe(wait)
            }
        }
        guard HostStatus.shared.offersTalk else {
            return tr("The host running now can't talk. It needs the Rust host: Settings → Host.", "当前运行的 host 不支持对话。需要 Rust host：见「设置 → 主机」。")
        }
        return nil
    }

    func start() {
        guard !isLive else { return }
        if let problem { return transcript.ended(problem: problem) }
        talkID += 1
        let id = talkID, audio = TalkAudio()
        let session = HostListenSession(
            hostBaseURL: AppSettings.hostURL, mode: .respond, outputLanguage: nil, endSilenceMs: AppSettings.defaultEndSilenceMs,
            dictionary: Vocabulary.shared.terms, speed: HostStatus.shared.fastAvailable ? "fast" : "accurate", cleanUp: false,
            history: AgentChat.history(of: exchanges),
            voice: audio) { [weak self] event in
            guard let self, self.talkID == id else { return }
            self.handle(event)
        }
        do {
            try audio.start { [session] chunk in session.sendAudio(chunk) } onPlayed: { [session] ms in
                session.played(ms: ms)
            } onStopped: { [weak self] in
                guard let self, self.talkID == id else { return }
                self.end(problem: tr("The microphone or speaker changed, so the talk ended. Start again.", "麦克风或扬声器已更换，对话已结束。请重新开始。"))
            }
        } catch {
            audio.stop()
            session.cancel()
            return transcript.ended(problem: error.localizedDescription)
        }
        muted = false
        (self.session, self.audio, began) = (session, audio, .now)
        HostSupervisor.shared.sessionStarted()
    }

    func end(problem: String? = nil) {
        guard isLive else { return }
        audio?.stop()
        // `stop` ends a talk at once. It needs a moment to be sent; after that the connection goes either way.
        if let session {
            session.stop()
            Task {
                try? await Task.sleep(for: .seconds(3))
                session.cancel()
            }
        }
        (session, audio, began) = (nil, nil, nil)
        talkID += 1
        keepLatest()
        transcript.ended(problem: problem)
        HostSupervisor.shared.sessionEnded()
        Task { await HostStatus.shared.refresh() }
    }

    func clear() {
        guard !isLive else { return }
        transcript = TalkTranscript()
        exchanges = []
    }

    /// The button the user clicked for the waiting question.
    func answer(approve: Bool) {
        guard let question = transcript.question else { return }
        session?.confirm(id: question.id, approve: approve)
        transcript.settled()
    }

    private func handle(_ event: HostListenSession.Event) {
        switch event {
        case .talk(let event):
            if case .answered(let n, let question, let answer, let notes) = event, !question.isEmpty {
                if latest?.n != n { keepLatest() }
                latest = (n, AgentTurn(question: question, answer: answer, failed: answer.isEmpty, notes: notes))
            }
            transcript.apply(event)
        case .failed(let message):
            end(problem: message)
        case .done:
            end()
        default:
            break
        }
    }

    private func keepLatest() {
        guard let turn = latest?.turn else { return }
        latest = nil
        exchanges = (exchanges + [turn]).suffix(10)
        if !turn.failed { History.shared.add(turn.question, mode: .respond, answer: turn.answer) }
    }

    /// Shows the window, like the Agent window: over other apps, on every space.
    func open() {
        if window == nil {
            let window = NSWindow(contentRect: NSRect(x: 0, y: 0, width: 440, height: 680),
                                  styleMask: [.titled, .closable, .resizable, .miniaturizable, .fullSizeContentView],
                                  backing: .buffered, defer: false)
            window.title = tr("OpenVoice — Talk", "OpenVoice — 对话")
            window.titlebarAppearsTransparent = true
            window.titleVisibility = .hidden
            window.appearance = NSAppearance(named: .darkAqua)
            window.backgroundColor = NSColor(TalkView.background)
            window.contentView = NSHostingView(rootView: TalkView(chat: self))
            window.level = .floating
            window.isReleasedWhenClosed = false
            window.collectionBehavior = [.canJoinAllSpaces, .fullScreenAuxiliary]
            window.delegate = self
            if let frame = NSScreen.main?.visibleFrame {
                window.setFrameOrigin(NSPoint(x: frame.maxX - 480, y: max(frame.minY, frame.midY - 340)))
            }
            self.window = window
        }
        NSApp.activate()
        window?.makeKeyAndOrderFront(nil)
        Task { await HostStatus.shared.refresh() }
    }

    func close() { window?.close() }

    /// No open microphone behind a closed window.
    func windowWillClose(_ notification: Notification) { end() }
}
