import AppKit
import Combine
import Foundation
import os

enum DictationStatus: Equatable {
    case idle
    /// The microphone streams to the host; each sentence is pasted when it ends.
    case listening
    /// Stopped; the host is finishing the last sentence.
    case finishing
    case error(String)
}

/// Hands-free dictation: tap a mode's hotkey to start listening, speak as
/// many sentences as you like (the host finds where each one ends, and its
/// transcript or translation is pasted at the cursor; Agent's answer goes
/// to the Agent window instead), tap the same key again or press Esc to
/// stop. Another mode's key is ignored meanwhile.
@MainActor
final class DictationController: ObservableObject {
    @Published private(set) var status: DictationStatus = .idle {
        didSet { overlay.canStop = status == .listening }
    }
    /// The running (or last) session's mode.
    @Published private(set) var mode: DictationMode = .transcribe

    /// A session with no speech for this long stops by itself.
    private static let silenceTimeout: Duration = .seconds(8)
    /// Summary stops listening just under the host's audio limit: past it the host would split the recording and
    /// send a summary per part. shortcut: the host's default max_audio_seconds (600); read /v1/capabilities when
    /// the app can talk to a host set lower.
    private static let summaryLimit: Duration = .seconds(595)
    /// After stop, how long to wait for the host's `done` before giving up.
    nonisolated private static let finishTimeout: Duration = .seconds(30)
    /// When this session started listening: Summary's wait after stop grows with the recording.
    private var listeningSince: ContinuousClock.Instant?

    private let log = Logger(subsystem: "dev.openvoice.app", category: "dictation")
    private let injector = TextInjector()
    /// How this session's sentences join as they are pasted (Transcribe, Translate).
    private var joiner = SentenceJoiner()
    private let overlay = OverlayWindowController.shared
    private let chat = AgentChat.shared
    private let translations = TranslateLog.shared
    /// The language this Translate session translates into.
    private var targetLanguage = ""
    private var hotkeys: [HotkeyMonitor] = []
    private var escape: EscapeKeyMonitor?
    private var session: HostListenSession?
    /// Changes whenever a session starts or ends, so that events an ended
    /// session had already queued can't act on the next one.
    private var sessionID = 0
    private var streamer: PCMStreamer?
    /// Agent with text selected: the selection. Its answer can replace it
    /// (Replace in the Agent window), and the session ends.
    private var editTarget: SelectionTarget?
    /// The latest edit's selection, until Replace or the next session.
    private var replaceTarget: SelectionTarget?
    private var timer: Task<Void, Never>?
    private var summaryTimer: Task<Void, Never>?
    private var hotkeyChange: AnyCancellable?
    private var hotkeysOnOff: AnyCancellable?
    private var inputMonitoringChange: AnyCancellable?

    init() {
        chat.onConfirm = { [weak self] id, approve in self?.session?.confirm(id: id, approve: approve) }
        chat.onReplace = { [weak self] answer in
            guard let self, let target = self.replaceTarget else { return "" }
            self.replaceTarget = nil
            switch await target.replace(with: answer, injector: self.injector) {
            case .replaced: return tr("Replaced.", "已替换。")
            case .copied(let why): return why
            }
        }
        chat.onClear = { [weak self] in
            guard let self, self.mode == .respond else { return }
            self.session?.reset()
        }
        // A new hotkey takes effect at once, without a relaunch.
        let settings = AppSettings.shared
        hotkeyChange = settings.$transcribeHotkey.combineLatest(settings.$translateHotkey, settings.$respondHotkey,
                                                                settings.$summaryHotkey).sink { [weak self] _ in
            // @Published fires before the property changes: read it after.
            DispatchQueue.main.async { self?.watchKeys() }
        }
        hotkeysOnOff = settings.$useHotkeys.dropFirst().sink { [weak self] _ in
            DispatchQueue.main.async { self?.watchKeys() }
        }
        // So does Input Monitoring: monitors made before it was granted
        // see nothing until they are made again.
        Task { await HostStatus.shared.refresh() }
        inputMonitoringChange = Permissions.shared.$inputMonitoring.dropFirst().filter { $0 }.sink { [weak self] _ in
            self?.watchKeys()
        }
    }

    private func watchKeys() {
        hotkeys.forEach { $0.invalidate() }
        let settings = AppSettings.shared
        // Hotkeys off: modes start from the menu bar dropdown; Esc still stops.
        hotkeys = !settings.useHotkeys ? [] : [(settings.transcribeHotkey, DictationMode.transcribe),
                                               (settings.translateHotkey, .translate),
                                               (settings.respondHotkey, .respond),
                                               (settings.summaryHotkey, .summarize)].map { key, mode in
            HotkeyMonitor(option: key) { [weak self] in self?.toggle(mode) }
        }
        escape?.invalidate()
        escape = EscapeKeyMonitor { [weak self] in
            if self?.status == .listening { self?.stop() }
        }
    }

    /// Starts a session in `mode`, or stops the one listening in it. A tap
    /// while the last sentence is still finishing is ignored.
    func toggle(_ mode: DictationMode) {
        switch status {
        case .idle, .error: start(mode)
        case .listening where mode == self.mode: stop()
        case .listening, .finishing: break
        }
    }

    private func start(_ mode: DictationMode) {
        // Audio goes only to an OpenVoice host, never to another program on its port.
        guard HostSupervisor.shared.hostIsUsable else {
            refuse(HostSupervisor.shared.state == .starting
                 ? tr("The host is still starting; try again in a moment.", "主机还在启动，请稍后再试。")
                 : tr("The host isn't running: see Settings → Host.", "主机没有运行：见「设置 → 主机」。"))
            return
        }
        // With the Translate window in front (a sentence being edited, say),
        // the translation would be pasted into it, not into the user's app.
        if mode == .translate, translations.windowIsKey {
            fail(tr("Click where the translation should go, then start Translate.", "请先点一下要放译文的地方，再开始翻译。"))
            return
        }
        let settings = AppSettings.shared
        // A host without the fast model would refuse every sentence.
        let speed: SpeechSpeed = HostStatus.shared.fastAvailable ? settings.speechSpeed : .accurate
        // Every sentence would fail while a model it needs is loading: the card
        // would show what was heard and paste nothing. Say why instead.
        if let wait = HostSupervisor.shared.wait(for: mode, fast: speed == .fast) {
            self.mode = mode
            refuse(Self.describe(wait))
            return
        }
        var context = AppContext.current()
        editTarget = nil
        replaceTarget = nil
        if mode == .respond, settings.editSelection, let target = SelectionTarget.current() {
            context["selected_text"] = target.text
            editTarget = target
        }
        sessionID += 1
        joiner = SentenceJoiner()
        let id = sessionID
        self.mode = mode
        let session = HostListenSession(hostBaseURL: AppSettings.hostURL, mode: mode,
                                        outputLanguage: mode == .translate ? settings.targetLanguage : nil,
                                        endSilenceMs: settings.endSilenceMs,
                                        dictionary: Vocabulary.shared.terms,
                                        replacements: Vocabulary.shared.replacements, speed: speed.rawValue,
                                        cleanUp: settings.cleanUp,
                                        history: mode == .respond ? chat.history : [],
                                        context: context,
                                        form: mode == .summarize ? settings.summaryForm.rawValue : nil) { [weak self] event in
            guard let self, self.sessionID == id else { return }
            self.handle(event)
        }
        let streamer = PCMStreamer()
        do {
            try streamer.start { [session] chunk in session.sendAudio(chunk) }
        } catch {
            session.cancel()
            fail(error.localizedDescription)
            return
        }
        self.session = session
        self.streamer = streamer
        status = .listening
        HostSupervisor.shared.sessionStarted()
        if mode == .respond {
            chat.sessionDidStart()
        } else {
            if mode == .translate {
                targetLanguage = settings.targetLanguage
                translations.sessionDidStart()
            }
            overlay.mode = mode
            overlay.onStop = { [weak self] in self?.stop() }
            overlay.show(.listening)
        }
        expire(after: Self.silenceTimeout) { $0.stop() }
        listeningSince = .now
        if mode == .summarize {
            summaryTimer = Task { [weak self] in
                try? await Task.sleep(for: Self.summaryLimit)
                guard !Task.isCancelled, let self, self.sessionID == id else { return }
                self.stop()
            }
        }
    }

    private func stop() {
        guard status == .listening else { return }
        streamer?.stop()
        streamer = nil
        status = .finishing
        if mode != .respond { overlay.show(.finishing) }
        session?.stop()
        let recorded = listeningSince.map { $0.duration(to: .now) } ?? .zero
        waitForFinish(extra: Self.finishWait(for: mode, recorded: recorded) - Self.finishTimeout)
    }

    /// How long to wait after stop for the host's `done`. Summary turns
    /// pause detection off, so the whole recording is transcribed and
    /// summarized only after stop: it gets a quarter of its length on top.
    nonisolated static func finishWait(for mode: DictationMode, recorded: Duration) -> Duration {
        finishTimeout + (mode == .summarize ? recorded / 4 : .zero)
    }

    /// Gives the host `finishTimeout` (or `extra` more) to send `done`.
    /// Agent restarts it on each piece of answer, so a long answer still
    /// being written isn't cut off.
    private func waitForFinish(extra: Duration = .zero) {
        expire(after: Self.finishTimeout + extra) { $0.fail(tr("The host didn't finish in time.", "Host 未能及时完成。")) }
    }

    private func handle(_ event: HostListenSession.Event) {
        switch event {
        case .ready:
            break
        case .partial(let text):
            guard status == .listening, !text.isEmpty else { break }
            if mode == .respond { chat.hear(text) } else { overlay.show(.live(text)) }
        case .speechStart:
            timer?.cancel()
        case .speechEnd:
            // speech_start stopped the silence timer: start it again.
            if status == .listening { expire(after: Self.silenceTimeout) { $0.stop() } }
            if mode == .respond { chat.thinking() }
        case .speechDropped:
            if status == .listening { expire(after: Self.silenceTimeout) { $0.stop() } }
            if mode == .respond { chat.hear("") } else { clearLiveText() }
        case .answerDelta(let text):
            chat.answerDelta(text)
            if status == .finishing { waitForFinish() }
        case .confirmRequest(let id, let label, let timeoutSeconds):
            chat.askForOK(id: id, label: label)
            // Keep listening, so a spoken yes or no is heard, and wait as
            // long as the host does.
            if status == .listening { timer?.cancel() } else { waitForFinish(extra: .seconds(timeoutSeconds)) }
        case .confirmAnswered:
            chat.actionSettled()
            if status == .listening { expire(after: Self.silenceTimeout) { $0.stop() } } else { waitForFinish() }
        case .transcript(let text, let raw, let notes) where mode == .respond:
            // Shown in the Agent window, never pasted: an answer landing in
            // whatever field has focus would be a surprise.
            let question = raw.trimmingCharacters(in: .whitespacesAndNewlines)
            guard !question.isEmpty else { chat.dropDraft(); break }
            let answer = text.trimmingCharacters(in: .whitespacesAndNewlines)
            let shown = answer.isEmpty ? tr("(No answer.)", "（没有回答。）") : answer
            chat.add(question: question, answer: shown, failed: answer.isEmpty, notes: notes,
                     replaceable: editTarget != nil)
            History.shared.add(question, mode: .respond, answer: shown)
            // An edit is one request, then the session ends. The answer may
            // not be a rewrite ("explain this"), so it replaces the selection
            // only when the user clicks Replace.
            if let target = editTarget {
                editTarget = nil
                replaceTarget = target
                stop()
            }
        case .translationFailed(let raw):
            // Nothing is pasted or kept: the user sees what was lost.
            let heard = raw.trimmingCharacters(in: .whitespacesAndNewlines)
            if !heard.isEmpty { translations.add(source: heard, translation: nil, language: targetLanguage) }
            overlay.flash(.error(tr("Couldn't translate, so nothing was pasted: ", "翻译失败，未粘贴：") + heard), for: 4) { [weak self] in self?.sessionCard }
        case .summaryFailed(let raw):
            // Not pasted as a summary, but not lost either: a summary can follow minutes of speech.
            let heard = raw.trimmingCharacters(in: .whitespacesAndNewlines)
            guard !heard.isEmpty else { clearLiveText(); break }
            NSPasteboard.general.clearContents()
            NSPasteboard.general.setString(heard, forType: .string)
            History.shared.add(heard, mode: .summarize)
            overlay.flash(.error(tr("Couldn't summarize, so what you said was copied: ", "摘要失败，已复制你说的内容：") + heard),
                          for: 4) { [weak self] in self?.sessionCard }
        case .transcript(let text, let raw, _):
            let text = text.trimmingCharacters(in: .whitespacesAndNewlines)
            guard !text.isEmpty else { clearLiveText(); break }
            let joined = mode == .transcribe || mode == .translate
            let pasted = injector.paste(joined ? joiner.next(text) : text)
            // In Translate and Summary, what was heard goes first and what was pasted under it.
            let rewritten = mode == .translate || mode == .summarize
            let heard = rewritten ? raw.trimmingCharacters(in: .whitespacesAndNewlines) : text
            let translation = rewritten ? text : nil
            History.shared.add(heard, mode: mode, translation: mode == .translate ? text : nil,
                               summary: mode == .summarize ? text : nil)
            if mode == .translate { translations.add(source: heard, translation: text, language: targetLanguage) }
            guard pasted else {
                if joined {  // the sentence as said, not the piece joined to the one before
                    NSPasteboard.general.clearContents()
                    NSPasteboard.general.setString(text, forType: .string)
                }
                overlay.flash(.error(tr("No text field to paste into, so it was copied: ", "没有可粘贴的输入框，已复制：") + text),
                              for: 4) { [weak self] in self?.sessionCard }
                break
            }
            // Then back to what the session is doing; `done` hides the card.
            overlay.flash(.result(heard, translation: translation), for: 2) { [weak self] in self?.sessionCard }
        case .sentenceFailed(let message, let retry):
            log.error("A sentence failed: \(message, privacy: .public)")
            if mode == .respond {
                if chat.liveQuestion.isEmpty {
                    chat.dropDraft()
                } else {
                    chat.add(question: chat.liveQuestion, answer: tr("Failed: ", "失败：") + message, failed: true)
                }
            } else if let retry {
                overlay.flash(.error(tr("That sentence failed; trying it again…", "这句话失败了，正在重试…")), for: 2) { [weak self] in
                    self?.sessionCard
                }
                Task { [mode] in self.retried(await FailedSentences.shared.retryOnce(retry, mode: mode)) }
            } else {
                // Only this sentence is lost: say so, then keep listening.
                overlay.flash(.error(tr("That sentence failed: ", "这句话失败了：") + message), for: 4) { [weak self] in
                    self?.sessionCard
                }
            }
        case .failed(let message):
            fail(message)
        case .done:
            if mode == .respond { chat.sessionDidEnd() }
            end()
            status = .idle
            if !overlay.isFlashing { overlay.hide() }
        }
    }

    /// Shows how the immediate retry of a failed sentence went. It may end
    /// after the session did; the card then goes once the flash is over.
    private func retried(_ outcome: FailedSentences.Outcome) {
        switch outcome {
        case .recovered(let text):
            overlay.flash(.recovered(text), for: 4) { [weak self] in self?.sessionCard }
        case .empty:
            clearLiveText()
        case .failed(let message):
            log.error("The retry failed: \(message, privacy: .public)")
            overlay.flash(.error(tr("That sentence failed again. It's under History, to retry: ", "这句话再次失败，可在「历史记录」中重试：")
                                 + message), for: 4) { [weak self] in self?.sessionCard }
        }
    }

    /// The card for what the session is doing now, or nil once it is over.
    private var sessionCard: OverlayContent? {
        switch status {
        case .listening: .listening
        case .finishing: .finishing
        default: nil
        }
    }

    /// A sentence ended with nothing to paste: take its partial text off
    /// the card, unless a result or error is still showing.
    private func clearLiveText() {
        guard !overlay.isFlashing, let card = sessionCard else { return }
        overlay.show(card)
    }

    private static func describe(_ wait: HostSupervisor.Wait) -> String {
        switch wait {
        case .loading(let service):
            tr("The \(service.label.lowercased()) is still loading; try again in a moment.",
               "\(service.label)还在加载，请稍后再试。")
        case .notDownloaded(let service):
            tr("The \(service.label.lowercased()) isn't downloaded yet: see the Model tab.",
               "\(service.label)还没下载：见「模型」标签页。")
        case .failed(let service):
            tr("The \(service.label.lowercased()) couldn't start: see Settings → Host.",
               "\(service.label)无法启动：见「设置 → 主机」。")
        }
    }

    private func fail(_ message: String) {
        log.error("Dictation failed: \(message, privacy: .public)")
        if mode == .respond { chat.sessionDidEnd() }
        end()
        status = .error(message)
        overlay.flash(.error(message), for: 4) { nil }
    }

    /// Dictation can't start until the host or a model is ready: says why,
    /// without leaving an error on the menu bar icon, which shows the
    /// hourglass while models load and the microphone once they are ready.
    private func refuse(_ message: String) {
        fail(message)
        status = .idle
    }

    /// Releases the microphone and the session.
    private func end() {
        let tail = joiner.finish()  // the last sentence's full stop, however the session ended
        if !tail.isEmpty { _ = injector.paste(tail) }
        HostSupervisor.shared.sessionEnded()
        translations.sessionDidEnd()
        timer?.cancel()
        timer = nil
        summaryTimer?.cancel()
        summaryTimer = nil
        streamer?.stop()
        streamer = nil
        session?.cancel()
        session = nil
        sessionID += 1
        Task { await HostStatus.shared.refresh() }
    }

    /// Runs `action` after `delay`, unless another expire() or end() comes first.
    private func expire(after delay: Duration, _ action: @escaping @MainActor (DictationController) -> Void) {
        timer?.cancel()
        timer = Task { [weak self] in
            try? await Task.sleep(for: delay)
            guard !Task.isCancelled, let self else { return }
            action(self)
        }
    }
}
