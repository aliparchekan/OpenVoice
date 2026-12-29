import SwiftUI

/// The Agent window: every exchange of this run, the question being heard
/// and its answer as it is written.
struct AgentChatView: View {
    @ObservedObject var chat: AgentChat
    @ObservedObject private var settings = AppSettings.shared
    @FocusState private var questionFocused: Bool

    var body: some View {
        VStack(spacing: 0) {
            HStack(spacing: 4) {
                BrandIconView(size: 12)
                Text("OpenVoice · \(DictationMode.respond.label)")
            }
            .font(.caption2)
            .foregroundStyle(.secondary)
            .padding([.horizontal, .top], 16)
            .padding(.bottom, 4)
            .frame(maxWidth: .infinity, alignment: .leading)

            ScrollViewReader { proxy in
                ScrollView {
                    LazyVStack(alignment: .leading, spacing: 18) {
                        if chat.turns.isEmpty && !chat.isListening {
                            Text(tr("Tap the Agent hotkey (\(settings.respondHotkey.displayName)) and ask something, or type below — each exchange will appear here and stay, instead of fading away.",
                                    "按一下 Agent 热键（\(settings.respondHotkey.displayName)）开始提问，或在下方输入——每一轮对话都会留在这里，不会消失。"))
                                .font(.callout)
                                .foregroundStyle(.secondary)
                                .padding(.top, 8)
                        }
                        ForEach(chat.turns) { turn in
                            VStack(alignment: .leading, spacing: 6) {
                                Text(turn.date, style: .time)
                                    .font(.caption2)
                                    .foregroundStyle(.secondary)
                                line("person.fill", turn.question, iconStyle: .secondary)
                                line("sparkles", turn.answer, iconStyle: Color.accentColor)
                                if !turn.notes.isEmpty {
                                    line("doc.text", tr("From your notes: ", "来自你的笔记：")
                                         + turn.notes.map { ($0 as NSString).lastPathComponent }.joined(separator: ", "),
                                         iconStyle: .secondary, textStyle: .secondary)
                                        .font(.caption)
                                        .help(turn.notes.joined(separator: "\n"))
                                }
                                if turn.replaceable {
                                    Button(tr("Replace selection", "替换选中的文字")) { chat.replace(turn.id) }
                                        .padding(.leading, 24)
                                        .help(tr("Put this answer in place of the text you selected",
                                                 "用这个回答替换你选中的文字"))
                                } else if let note = turn.note {
                                    Text(note).font(.caption).foregroundStyle(.secondary).padding(.leading, 24)
                                }
                            }
                        }
                        draft
                        Color.clear.frame(height: 1).id("bottom")
                    }
                    .padding(16)
                }
                .onChange(of: chat.turns.count) { scrollToBottom(proxy) }
                .onChange(of: chat.liveQuestion) { scrollToBottom(proxy) }
                .onChange(of: chat.liveAnswer) { scrollToBottom(proxy) }
                .onChange(of: chat.isThinking) { scrollToBottom(proxy) }
            }
            Divider()
            HStack(spacing: 8) {
                TextField(tr("Ask, or follow up…", "提问或追问…"), text: $chat.draftText)
                    .textFieldStyle(.roundedBorder)
                    .focused($questionFocused)
                    .onSubmit(send)
                    .onExitCommand { chat.draftText = "" }
                Button {
                    chat.onMicrophone?()
                } label: {
                    Image(systemName: chat.isListening ? "stop.circle.fill" : "mic.circle.fill")
                        .font(.title2)
                        .foregroundStyle(chat.isListening ? Color.red : Color.accentColor)
                }
                .buttonStyle(.borderless)
                .disabled(chat.isAsking)
                .help(chat.isListening
                      ? tr("Stop listening", "停止聆听")
                      : tr("Ask by voice (or tap \(settings.respondHotkey.displayName))", "用语音提问（或按 \(settings.respondHotkey.displayName)）"))
                Button(action: send) {
                    Image(systemName: "arrow.up.circle.fill")
                        .font(.title2)
                }
                .buttonStyle(.borderless)
                .disabled(!chat.canAsk || chat.draftText.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty)
                .help(tr("Ask (Return)", "提问（回车）"))
            }
            .padding([.horizontal, .top], 10)
            .onChange(of: chat.draftFilled) { questionFocused = true }
            HStack {
                Text(tr("\(chat.turns.count) exchanges this run", "本次运行 \(chat.turns.count) 轮对话"))
                    .font(.caption)
                    .foregroundStyle(.secondary)
                Spacer()
                Toggle(tr("Review before sending", "发送前检查"), isOn: $settings.agentDraft)
                    .toggleStyle(.switch)
                    .controlSize(.mini)
                    .font(.caption)
                    .help(tr("Off: a spoken question is asked at once. On: it goes into the box above, to check and edit; Return asks it, Esc clears it.",
                             "关闭：说出的问题立即提问。开启：问题先放进上方输入框，检查修改后按回车提问，按 Esc 清空。"))
                Button(tr("Clear", "清空"), role: .destructive) { chat.clear() }
                    .disabled(chat.turns.isEmpty)
            }
            .padding(10)
        }
        .frame(minWidth: 360, minHeight: 300)
    }

    /// The question being heard and its answer so far; "Listening…" when
    /// there is neither, and "Not listening" once the session has ended.
    @ViewBuilder
    private var draft: some View {
        if !chat.liveQuestion.isEmpty || chat.isThinking || chat.taskText != nil {
            VStack(alignment: .leading, spacing: 6) {
                if !chat.liveQuestion.isEmpty {
                    line("person.fill", chat.liveQuestion, iconStyle: .secondary, textStyle: .secondary)
                }
                if let action = chat.pendingAction {
                    VStack(alignment: .leading, spacing: 6) {
                        line("hand.raised.fill", tr("Waiting for your OK: \(action.label). Say yes or no, or:",
                                                    "等你确认：\(action.label)。说“是”或“否”，或点："),
                             iconStyle: Color.orange)
                        HStack {
                            Button(tr("Allow", "允许")) { chat.answer(approve: true) }
                            Button(tr("Decline", "拒绝")) { chat.answer(approve: false) }
                        }
                        .disabled(chat.isSending)
                        .padding(.leading, 24)
                    }
                }
                if let choice = chat.pendingChoice {
                    VStack(alignment: .leading, spacing: 6) {
                        line("hand.raised.fill", choice.label, iconStyle: Color.orange)
                        HStack {
                            ForEach(AgentChat.choiceButtons(kind: choice.kind, choices: choice.choices), id: \.choice) { button in
                                Button(button.label) { chat.choose(button.choice) }
                            }
                        }
                        .disabled(chat.isSending)
                        .padding(.leading, 24)
                    }
                }
                if let task = chat.taskText {
                    HStack(alignment: .top, spacing: 8) {
                        VStack(alignment: .leading, spacing: 2) {
                            line("desktopcomputer", task, iconStyle: Color.accentColor)
                            if !chat.taskStep.isEmpty {
                                Text(chat.taskStep).font(.caption).foregroundStyle(.secondary).padding(.leading, 24)
                            }
                        }
                        Button(action: chat.stopTask) {
                            Label(chat.isStopping ? tr("Stopping…", "正在停止…") : tr("Stop", "停止"), systemImage: "stop.fill")
                        }
                        .controlSize(.small)
                        .help(tr("Stop the task (or tap the Agent hotkey, or press Esc)", "停止任务（也可按 Agent 热键或 Esc）"))
                    }
                }
                if let undelivered = chat.undelivered {
                    line("exclamationmark.triangle.fill", undelivered, iconStyle: Color.orange)
                }
                if !chat.liveAnswer.isEmpty {
                    line("sparkles", chat.liveAnswer, iconStyle: Color.accentColor, textStyle: .secondary)
                } else if chat.isThinking {
                    line("sparkles", tr("Thinking…", "思考中…"), iconStyle: Color.accentColor, textStyle: .secondary)
                }
            }
        } else if chat.isListening {
            HStack(spacing: 8) {
                Image(systemName: "mic.fill")
                    .foregroundStyle(Color.accentColor)
                Text(settings.agentDraft ? tr("Listening… your words go into the box below to check.", "正在聆听…你说的话会放进下方输入框供检查。")
                                         : tr("Listening…", "正在聆听…"))
                    .foregroundStyle(.secondary)
            }
        } else if !chat.turns.isEmpty {
            // A session also stops by itself after a silence: say so, and how to go on.
            // Hotkeys off (#194): the key does nothing, so only the button is named.
            line("mic.slash", settings.useHotkeys
                 ? tr("Not listening. Click the microphone or tap \(settings.respondHotkey.displayName) to keep asking.",
                      "已停止聆听。点麦克风或按一下 \(settings.respondHotkey.displayName) 继续提问。")
                 : tr("Not listening. Click the microphone to keep asking.", "已停止聆听。点麦克风继续提问。"),
                 iconStyle: .secondary, textStyle: .secondary)
        }
    }

    private func line(_ icon: String, _ text: String, iconStyle: some ShapeStyle,
                      textStyle: some ShapeStyle = .primary) -> some View {
        HStack(alignment: .top, spacing: 8) {
            Image(systemName: icon)
                .foregroundStyle(iconStyle)
                .frame(width: 16)
            Text(text)
                .foregroundStyle(textStyle)
                .textSelection(.enabled)
        }
        .frame(maxWidth: .infinity, alignment: .leading)
    }

    /// Asks what was typed, unless a question is being heard or answered;
    /// the text then stays, to send once that is done.
    private func send() {
        guard chat.canAsk, !chat.draftText.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty else { return }
        chat.ask(chat.draftText)
        chat.draftText = ""
        questionFocused = true
    }

    private func scrollToBottom(_ proxy: ScrollViewProxy) {
        withAnimation(.easeInOut(duration: 0.15)) {
            proxy.scrollTo("bottom", anchor: .bottom)
        }
    }
}
