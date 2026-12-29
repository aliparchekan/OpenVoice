import AppKit
import Carbon.HIToolbox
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

    /// A session with no speech for this long stops by itself. Agent counts
    /// from the end of the answer, not of the question, so writing and
    /// reading it don't use up the time, and waits longer: a conversation
    /// has longer gaps than dictation.
    nonisolated static func silenceTimeout(for mode: DictationMode) -> Duration {
        mode == .respond ? .seconds(30) : .seconds(8)
    }
    /// How long a pause ends an utterance. In Agent each one is a question
    /// answered at once, so a pause to think would send half of it: it waits
    /// at least 1.5 s (a late answer costs less than a wrong one).
    nonisolated static func endSilenceMs(for mode: DictationMode, setting: Int) -> Int {
        mode == .respond ? max(setting, 1500) : setting
    }
    /// Summary stops listening just under the host's audio limit: past it the host would split the recording and
    /// send a summary per part. shortcut: the host's default max_audio_seconds (600); read /v1/capabilities when
    /// the app can talk to a host set lower.
    private static let summaryLimit: Duration = .seconds(595)
    /// After stop, how long to wait for the host's `done` before giving up.
    nonisolated private static let finishTimeout: Duration = .seconds(30)
    /// Between speech_start and speech_end: an Agent answer finishing then
    /// doesn't start the silence timer under the next question.
    private var speaking = false
    /// A computer-use task runs: the silence timer must not end the session under it.
    private var taskRunning = false
    /// When this session started listening: Summary's wait after stop grows with the recording.
    private var listeningSince: ContinuousClock.Instant?

    private let log = Logger(subsystem: "dev.openvoice.app", category: "dictation")
    private let injector = TextInjector()
    /// This Agent session writes the question into the Agent window's box
    /// to review, instead of asking it (AppSettings.agentDraft).
    private var drafting = false
    /// How this session's sentences join as they are pasted (Transcribe, Translate).
    private var joiner = SentenceJoiner()
    /// The app the last joined piece was pasted into, and whether a key or click went to another app
    /// since: then the cursor may have moved, and the next sentence starts afresh.
    private var pastedInto: InsertTarget?
    private var inputSincePaste = false
    private var inputMonitor: Any?
    private let overlay = OverlayWindowController.shared
    private let chat = AgentChat.shared
    private let translations = TranslateLog.shared
    /// The language this Translate session translates into.
    private var targetLanguage = ""
    /// Insert after I confirm: this session collects `draft` instead of
    /// pasting each sentence, for `target`, where the user started.
    private var confirming = false
    private var draft = ""
    private var target: InsertTarget?
    /// A finished draft waiting for a second tap of its hotkey (insert) or Esc (discard).
    private var pending: (mode: DictationMode, text: String, target: InsertTarget?)?
    /// The session was started by holding the hotkey: letting go stops it.
    private var holding = false
    private var hotkeys: [HotkeyMonitor] = []
    private var escape: EscapeKeyMonitor?
    private var session: HostListenSession?
    /// Changes whenever a session starts or ends, so that events an ended
    /// session had already queued can't act on the next one.
    private var sessionID = 0
    /// This session and the app it writes to, for History.
    private var historySource: HistorySource?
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
        chat.onConfirm = { [weak self] id, approve, done in
            guard let session = self?.session else { return done(.failed) }
            session.confirm(id: id, approve: approve, done: done)
        }
        chat.onChoose = { [weak self] id, choice, done in
            guard let session = self?.session else { return done(.failed) }
            session.choose(id: id, choice: choice, done: done)
        }
        chat.onStopTask = { [weak self] done in
            guard let session = self?.session else { return done(.failed) }
            session.stopTask(done: done)
        }
        chat.onEndSession = { [weak self] in
            guard let self, self.mode == .respond else { return }
            self.stop()
        }
        chat.onReplace = { [weak self] answer in
            guard let self, let target = self.replaceTarget else { return "" }
            self.replaceTarget = nil
            switch await target.replace(with: answer, injector: self.injector) {
            case .replaced: return tr("Replaced.", "已替换。")
            case .copied(let why): return why
            }
        }
        chat.onMicrophone = { [weak self] in self?.toggle(.respond) }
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
        // A recording in Settings ends with any change to the hotkeys; their registration is checked again.
        HotkeyRecorder.shared.end()
        HotkeyRecorder.shared.unavailable = []
        hotkeys.forEach { $0.invalidate() }
        let settings = AppSettings.shared
        // Hotkeys off: modes start from the menu bar dropdown; Esc still stops.
        hotkeys = !settings.useHotkeys ? [] : [(settings.transcribeHotkey, DictationMode.transcribe),
                                               (settings.translateHotkey, .translate),
                                               (settings.respondHotkey, .respond),
                                               (settings.summaryHotkey, .summarize)].map { key, mode in
            HotkeyMonitor(option: key, onTap: { [weak self] in self?.toggle(mode) },
                          onHold: { [weak self] hold in self?.hold(mode, hold) })
        }
        escape?.invalidate()
        escape = EscapeKeyMonitor { [weak self] in
            guard let self else { return }
            switch Self.escapeAction(draftPending: self.pending != nil, listening: self.status == .listening,
                                     agentWindowKey: self.chat.windowIsKey) {
            case .discardDraft: self.discardDraft()
            case .stopListening: self.stop()
            case .stopTask: self.chat.stopTask()
            case .nothing: break
            }
        }
    }

    enum EscapeAction: Equatable { case discardDraft, stopListening, stopTask, nothing }

    /// What Esc does. Esc is watched in every app, so a typed task stops only while the Agent window is key: an Esc
    /// meant for another app (closing a dialog, leaving full screen) must not stop it. A listen session stops anywhere.
    nonisolated static func escapeAction(draftPending: Bool, listening: Bool, agentWindowKey: Bool) -> EscapeAction {
        if draftPending { return .discardDraft }
        if listening { return .stopListening }
        return agentWindowKey ? .stopTask : .nothing
    }

    /// Starts a session in `mode`, or stops the one listening in it. A tap
    /// while the last sentence is still finishing is ignored.
    func toggle(_ mode: DictationMode) {
        // A draft waits: its own key inserts it, the others only say so until it's settled.
        if let pending {
            if pending.mode == mode {
                insertDraft()
            } else {
                overlay.flash(.error(tr("Insert or discard the draft first.", "请先插入或丢弃草稿。")), for: 2) { [weak self] in
                    self?.draftCard
                }
            }
            return
        }
        switch status {
        case .idle, .error: start(mode)
        case .listening where mode == self.mode: stop()
        case .listening, .finishing: break
        }
    }

    /// Hold to talk: listens while the key is held, as one utterance.
    private func hold(_ mode: DictationMode, _ hold: HotkeyMonitor.Hold) {
        switch hold {
        case .start:
            guard AppSettings.shared.holdToTalk, pending == nil, status == .idle || isError else { return }
            start(mode, pushToTalk: true)
        case .end:
            if holding, mode == self.mode, status == .listening { stop() }
        case .cancel:
            // Another key or click while held: a shortcut, not dictation.
            guard holding, mode == self.mode, status == .listening else { return }
            if mode == .respond { chat.sessionDidEnd() }
            confirming = false
            end()
            status = .idle
            overlay.hide()
        }
    }

    private var isError: Bool { if case .error = status { true } else { false } }

    private func start(_ mode: DictationMode, pushToTalk: Bool = false) {
        // Both would hear the same words.
        guard !TalkChat.shared.isLive else {
            refuse(tr("End the talk with Agent first.", "请先结束与 Agent 的对话。"))
            return
        }
        // Audio goes only to an OpenVoice host, never to another program on its port.
        guard HostSupervisor.shared.hostIsUsable else {
            refuse(HostSupervisor.shared.state == .starting
                 ? tr("The host is still starting; try again in a moment.", "主机还在启动，请稍后再试。")
                 : tr("The host isn't running: see Settings → Host.", "主机没有运行：见「设置 → 主机」。"))
            return
        }
        // Their windows would float over the walkthrough, which frees them from its Try it step on.
        if let window: OnboardingRules.OtherWindow = mode == .respond ? .agent : mode == .translate ? .translate : nil,
           OnboardingRules.blocks(window, during: KnownWindows.shared.walkthrough) {
            refuse(tr("You can try \(mode.label) from the walkthrough's Try it step.", "到新手指南的“试一试”步骤就可以试用\(mode.label)了。"))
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
        historySource = HistorySource.current()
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
        // An edit of selected text stays one spoken request: a reviewed,
        // typed question can't carry the selection.
        drafting = mode == .respond && settings.agentDraft && editTarget == nil
        let session = HostListenSession(hostBaseURL: AppSettings.hostURL, mode: mode,
                                        outputLanguage: mode == .translate ? settings.targetLanguage : nil,
                                        endSilenceMs: Self.endSilenceMs(for: mode, setting: settings.endSilenceMs),
                                        dictionary: Vocabulary.shared.terms,
                                        replacements: Vocabulary.shared.replacements, speed: speed.rawValue,
                                        cleanUp: settings.cleanUp,
                                        history: mode == .respond ? chat.history : [],
                                        context: context,
                                        form: mode == .summarize ? settings.summaryForm.rawValue : nil,
                                        pushToTalk: pushToTalk, draft: drafting,
                                        computer: mode == .respond ? settings.computerUse.sent(
                                            hostOffers: HostStatus.shared.offersComputerUse,
                                            modelReady: HostSupervisor.shared.computerUseWait == nil) : nil) { [weak self] event in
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
        holding = pushToTalk
        confirming = (mode == .transcribe || mode == .translate) && settings.insertMode == .afterConfirm
        draft = ""
        target = confirming ? InsertTarget.current() : nil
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
        // Held: it stops when the key is let go, however long the silence.
        speaking = false
        if !pushToTalk { armSilenceTimer(after: .start) }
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
        chat.stopTask()  // the task first, then the session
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
        case .ready, .talk:  // a talk has its own window (TalkChat)
            break
        case .partial(let text):
            guard status == .listening, !text.isEmpty else { break }
            // The held mark belongs to the draft; pasted as they come, it went with the sentence before.
            if mode == .respond { chat.hear(text) } else { overlay.show(.live(Self.joined(confirming ? draft + joiner.held : draft, text))) }
        case .speechStart:
            speaking = true
            timer?.cancel()
        case .speechEnd:
            // speech_start stopped the silence timer: start it again. Agent's
            // 30 s start once the answer is complete (transcript or failure).
            speaking = false
            if mode == .respond && !drafting { chat.thinking() }
            armSilenceTimer(after: .speechEnd)
        case .speechDropped:
            speaking = false
            armSilenceTimer(after: .speechDropped)
            if mode == .respond { chat.hear("") } else { clearLiveText() }
        case .answerDelta(let text):
            chat.answerDelta(text)
            armSilenceTimer(after: .answerDelta)
            if status == .finishing { waitForFinish() }
        case .confirmRequest(let id, let label, let timeoutSeconds):
            chat.askForOK(id: id, label: label)
            // Keep listening, so a spoken yes or no is heard, and wait as
            // long as the host does.
            if status == .listening { timer?.cancel() } else { waitForFinish(extra: .seconds(timeoutSeconds)) }
        case .taskStarted(let text):
            taskRunning = true
            timer?.cancel()
            chat.taskStarted(text)
            if status == .finishing { waitForFinish() }
        case .taskStep(let text):
            chat.taskStepped(text)
            if status == .finishing { waitForFinish() }
        case .taskEnded(_, _, let apps):
            taskRunning = false
            chat.taskEnded(alwaysApps: apps)
            if status == .listening { armSilenceTimer(after: .taskEnded) } else { waitForFinish() }
        case .choiceRequest(let id, let kind, let label, let choices, let timeoutSeconds):
            chat.askForChoice(id: id, kind: kind, label: label, choices: choices)
            if status == .listening { timer?.cancel() } else { waitForFinish(extra: .seconds(timeoutSeconds)) }
        case .confirmAnswered:
            chat.actionSettled()
            if status == .listening { armSilenceTimer(after: .confirmAnswered) } else { waitForFinish() }
        case .transcript(let text, let raw, _) where mode == .respond && drafting:
            armSilenceTimer(after: .answerDone)
            // To review: into the Agent window's box, asked only on Return.
            let heard = text.trimmingCharacters(in: .whitespacesAndNewlines)
            chat.addToDraft(heard.isEmpty ? raw.trimmingCharacters(in: .whitespacesAndNewlines) : heard)
        case .transcript(let text, let raw, let notes) where mode == .respond:
            armSilenceTimer(after: .answerDone)
            // Shown in the Agent window, never pasted: an answer landing in
            // whatever field has focus would be a surprise.
            let question = raw.trimmingCharacters(in: .whitespacesAndNewlines)
            guard !question.isEmpty else { chat.dropDraft(); break }
            let answer = text.trimmingCharacters(in: .whitespacesAndNewlines)
            let shown = answer.isEmpty ? tr("(No answer.)", "（没有回答。）") : answer
            chat.add(question: question, answer: shown, failed: answer.isEmpty, notes: notes,
                     replaceable: editTarget != nil)
            History.shared.add(question, mode: .respond, answer: shown, source: historySource)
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
            History.shared.add(heard, mode: .summarize, source: historySource)
            overlay.flash(.error(tr("Couldn't summarize, so what you said was copied: ", "摘要失败，已复制你说的内容：") + heard),
                          for: 4) { [weak self] in self?.sessionCard }
        case .transcript(let text, let raw, _):
            let text = text.trimmingCharacters(in: .whitespacesAndNewlines)
            guard !text.isEmpty else { clearLiveText(); break }
            if confirming {
                draft += joiner.next(text)
                let heard = mode == .translate ? raw.trimmingCharacters(in: .whitespacesAndNewlines) : text
                History.shared.add(heard, mode: mode, translation: mode == .translate ? text : nil,
                                   raw: raw, source: historySource)
                if mode == .translate { translations.add(source: heard, translation: text, language: targetLanguage) }
                if !overlay.isFlashing, let card = sessionCard { overlay.show(card) }
                break
            }
            let joined = mode == .transcribe || mode == .translate
            let front = NSWorkspace.shared.frontmostApplication?.processIdentifier
            let cursor = Self.cursor(pastedApp: pastedInto?.pid, frontApp: front, pastedField: pastedInto?.element,
                                     focusedField: front.flatMap(TextInjector.focusedElement(of:)), inputSincePaste: inputSincePaste)
            let piece = joined ? Self.nextPiece(text, joiner: &joiner, cursor: cursor) : (delete: 0, text: text)
            // With nowhere to paste, the sentence as said is copied, not the piece joined to the one before.
            let pasted = injector.paste(piece.text, deleting: piece.delete, fallback: text)
            // In Translate and Summary, what was heard goes first and what was pasted under it.
            let rewritten = mode == .translate || mode == .summarize
            let heard = rewritten ? raw.trimmingCharacters(in: .whitespacesAndNewlines) : text
            let translation = rewritten ? text : nil
            History.shared.add(heard, mode: mode, translation: mode == .translate ? text : nil,
                               summary: mode == .summarize ? text : nil, raw: raw, source: historySource)
            if mode == .translate { translations.add(source: heard, translation: text, language: targetLanguage) }
            guard pasted else {
                if joined { _ = joiner.finish() }  // nothing to carry on: the next sentence starts afresh
                overlay.flash(.error(copiedInstead(text)), for: 4) { [weak self] in self?.sessionCard }
                break
            }
            if joined {
                pastedInto = InsertTarget.current()
                inputSincePaste = false
                watchInput()
            }
            // Then back to what the session is doing; `done` hides the card.
            overlay.flash(.result(heard, translation: translation), for: 2) { [weak self] in self?.sessionCard }
        case .sentenceFailed(let message, let retry):
            log.error("A sentence failed: \(message, privacy: .public)")
            if mode == .respond {
                armSilenceTimer(after: .answerDone)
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
            let finished = confirming ? draft + joiner.held : ""
            end()
            status = .idle
            if !finished.isEmpty {
                waitForConfirm(finished)
            } else if !overlay.isFlashing {
                overlay.hide()
            }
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
        case .listening: confirming && !draft.isEmpty ? .live(draft + joiner.held) : .listening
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

    static func describe(_ wait: HostSupervisor.Wait) -> String {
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
        let finished = confirming ? draft + joiner.held : ""
        end()
        status = .error(message)
        // What was said before the failure is kept, to insert or copy.
        if !finished.isEmpty { pending = (mode, finished, target) }
        overlay.flash(.error(message), for: 4) { [weak self] in self?.draftCard }
    }

    /// After I confirm: the finished draft waits for its hotkey or Esc.
    private func waitForConfirm(_ text: String) {
        pending = (mode, text, target)
        if let draftCard { overlay.show(draftCard) }
    }

    private var draftCard: OverlayContent? {
        guard let pending else { return nil }
        let settings = AppSettings.shared
        let key = switch pending.mode {
        case .translate: settings.translateHotkey
        case .respond: settings.respondHotkey
        default: settings.transcribeHotkey
        }
        // Hotkeys off: the mode's menu bar item inserts it (toggle).
        guard settings.useHotkeys else {
            return .draft(pending.text, hint: tr("Choose \(pending.mode.label) in the menu bar to insert it where you started · Esc to discard (it's copied)",
                                                 "在菜单栏中选择“\(pending.mode.label)”插入到开始的位置 · 按 Esc 丢弃（会复制）"))
        }
        return .draft(pending.text, hint: tr("Tap \(key.displayName) to insert it where you started · Esc to discard (it's copied)",
                                             "按一下 \(key.displayName) 插入到开始的位置 · 按 Esc 丢弃（会复制）"))
    }

    /// Why `text` was copied, not pasted. For an app the user didn't add under Choose Apps, also offers to add it.
    private func copiedInstead(_ text: String) -> String {
        guard let app = injector.notChosen else {
            return tr("No text field to paste into, so it was copied: ", "没有可粘贴的输入框，已复制：") + text
        }
        ChooseAppPrompt.offer(app)
        let name = app.localizedName ?? tr("this app", "这个 App")
        return tr("OpenVoice isn't allowed to paste into \(name), so it was copied: ", "OpenVoice 未获准向 \(name) 粘贴，已复制：") + text
    }

    /// Pastes the draft where the user started, if that still has focus;
    /// otherwise copies it, so it doesn't land in the wrong place.
    private func insertDraft() {
        guard let pending else { return }
        self.pending = nil
        if pending.target?.hasFocus == true {
            if injector.paste(pending.text) {
                overlay.flash(.result(pending.text), for: 2) { nil }
            } else {
                overlay.flash(.error(copiedInstead(pending.text)), for: 4) { nil }
            }
        } else {
            NSPasteboard.general.clearContents()
            NSPasteboard.general.setString(pending.text, forType: .string)
            overlay.flash(.error(tr("Focus moved, so it was copied instead of inserted: ", "焦点已移开，所以改为复制，未插入：")
                                 + pending.text), for: 4) { nil }
        }
    }

    /// Esc works from any app, so it may have been meant for something else
    /// (closing a dialog): the draft is copied, not lost.
    private func discardDraft() {
        guard let pending else { return }
        self.pending = nil
        NSPasteboard.general.clearContents()
        NSPasteboard.general.setString(pending.text, forType: .string)
        overlay.flash(.error(tr("Discarded, and copied in case you need it: ", "已丢弃，并已复制以防需要：") + pending.text),
                      for: 3) { nil }
    }

    /// Live text after a draft's sentences (SentenceJoiner joins the sentences):
    /// with a space, except next to Chinese or Japanese text.
    nonisolated static func joined(_ draft: String, _ sentence: String) -> String {
        guard let last = draft.unicodeScalars.last, let first = sentence.unicodeScalars.first else { return draft + sentence }
        let unspaced = { (c: Unicode.Scalar) in (0x3000...0x30FF).contains(c.value) || (0x3400...0x9FFF).contains(c.value)
            || (0xFF00...0xFFEF).contains(c.value) }
        return unspaced(last) || unspaced(first) ? draft + sentence : draft + " " + sentence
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
        inputMonitor.map(NSEvent.removeMonitor)
        inputMonitor = nil
        HostSupervisor.shared.sessionEnded()
        translations.sessionDidEnd()
        holding = false
        confirming = false
        draft = ""
        timer?.cancel()
        timer = nil
        summaryTimer?.cancel()
        summaryTimer = nil
        streamer?.stop()
        streamer = nil
        session?.cancel()
        session = nil
        sessionID += 1
        taskRunning = false
        Task { await HostStatus.shared.refresh() }
    }

    /// What happened, for the silence timer.
    enum SilenceCue { case start, speechEnd, speechDropped, confirmAnswered, answerDelta, answerDone, taskEnded }

    /// How long after `cue` a silent session stops, or nil to leave the timer as it is. Agent's
    /// own 30 s start only when the answer is done; until then a longer bound, renewed by each
    /// piece of answer, only ends a session whose host stopped reporting.
    nonisolated static func silenceDelay(after cue: SilenceCue, mode: DictationMode, taskRunning: Bool = false) -> Duration? {
        // A computer-use task can run for minutes without a word; it ends the session when it ends.
        if taskRunning { return nil }
        let answering: Duration = .seconds(90)  // past the host's 60 s wait for a tool or model
        switch cue {
        case .start, .speechDropped, .answerDone, .taskEnded: return silenceTimeout(for: mode)
        case .speechEnd, .confirmAnswered: return mode == .respond ? answering : silenceTimeout(for: mode)
        case .answerDelta: return mode == .respond ? answering : nil
        }
    }

    /// While listening and not hearing speech, stops the session after `silenceDelay`.
    private func armSilenceTimer(after cue: SilenceCue) {
        guard status == .listening, !speaking, let delay = Self.silenceDelay(after: cue, mode: mode, taskRunning: taskRunning) else { return }
        expire(after: delay) { $0.stop() }
    }

    /// Notes a key or click that goes to another app. A global monitor sees no input to OpenVoice's own
    /// windows (the card's Stop button) and no system hotkey; our own ⌘V carries our process ID.
    private func watchInput() {
        guard inputMonitor == nil else { return }
        let mine = Int64(getpid())
        inputMonitor = NSEvent.addGlobalMonitorForEvents(matching: [.keyDown, .leftMouseDown, .rightMouseDown, .otherMouseDown]) {
            [weak self] event in
            guard Self.movesCursor(event.type, keyCode: event.type == .keyDown ? event.keyCode : nil,
                                   fromUs: event.cgEvent?.getIntegerValueField(.eventSourceUnixProcessID) == mine)
            else { return }
            MainActor.assumeIsolated { self?.inputSincePaste = true }
        }
    }

    /// Where the cursor is, compared with where the last piece went.
    enum Cursor { case moved, sameApp, sameField }

    /// `.moved` if another app is in front, a key or click went to one since, or another field of the same app
    /// has focus (another window, ⌘`). `.sameField` only if the same field has focus: only then is the last
    /// full stop deleted for a comma (#216 review). `.sameApp` if the field can't be read: joined, nothing deleted.
    nonisolated static func cursor(pastedApp: pid_t?, frontApp: pid_t?, pastedField: AXUIElement?, focusedField: AXUIElement?,
                                   inputSincePaste: Bool) -> Cursor {
        guard pastedApp != nil, pastedApp == frontApp, !inputSincePaste else { return .moved }
        guard let pastedField, let focusedField else { return .sameApp }
        return CFEqual(pastedField, focusedField) ? .sameField : .moved
    }

    /// Whether a key or click may have moved the cursor: not our own ⌘V, and not Esc, which stops the session.
    nonisolated static func movesCursor(_ type: NSEvent.EventType, keyCode: UInt16?, fromUs: Bool) -> Bool {
        !fromUs && keyCode != UInt16(kVK_Escape)
    }

    /// The next sentence as pasted: joined to the one before only if the cursor stayed where that one went;
    /// otherwise it starts afresh, and the old full stop, spacing and capitals stay as they are.
    nonisolated static func nextPiece(_ text: String, joiner: inout SentenceJoiner, cursor: Cursor) -> (delete: Int, text: String) {
        if cursor == .moved { joiner = SentenceJoiner() }
        return joiner.nextPasted(text, mayDelete: cursor == .sameField)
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
