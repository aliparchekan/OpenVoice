import AppKit
import SwiftUI

/// The Translate window: each sentence of this run, what was heard on the
/// left and its translation on the right. A source can be edited once
/// listening stops; Return translates it again.
struct TranslateView: View {
    @ObservedObject var log: TranslateLog
    @ObservedObject private var settings = AppSettings.shared

    var body: some View {
        VStack(spacing: 0) {
            HStack(spacing: 4) {
                BrandIconView(size: 12)
                Text("OpenVoice · \(DictationMode.translate.label)")
                Spacer()
                if log.isListening {
                    Text(tr("Listening: stop to edit a sentence", "正在聆听：停止后可编辑句子"))
                }
            }
            .font(.caption2)
            .foregroundStyle(.secondary)
            .padding([.horizontal, .top], 16)
            .padding(.bottom, 8)

            ScrollViewReader { proxy in
                ScrollView {
                    LazyVStack(alignment: .leading, spacing: 14) {
                        if log.sentences.isEmpty {
                            Text(tr("Tap the Translate hotkey (\(settings.translateHotkey.displayName)) and speak: each sentence shows here next to its translation. Click a sentence's pencil to correct it and translate it again.",
                                    "按一下翻译热键（\(settings.translateHotkey.displayName)）并说话：每句话会和译文并排显示在这里。点句子旁的铅笔可修改原文并重新翻译。"))
                                .font(.callout)
                                .foregroundStyle(.secondary)
                        }
                        ForEach(log.sentences) { sentence in
                            TranslatedRow(sentence: sentence, canEdit: !log.isListening) { edited in
                                Task { await log.retranslate(sentence.id, source: edited) }
                            }
                            Divider()
                        }
                        Color.clear.frame(height: 1).id("bottom")
                    }
                    .padding(.horizontal, 16)
                }
                .onChange(of: log.sentences.count) {
                    withAnimation(.easeInOut(duration: 0.15)) { proxy.scrollTo("bottom", anchor: .bottom) }
                }
            }
            Divider()
            HStack {
                Text(tr("\(log.sentences.count) sentences this run", "本次运行 \(log.sentences.count) 句"))
                    .font(.caption)
                    .foregroundStyle(.secondary)
                Spacer()
                Button(tr("Clear", "清空"), role: .destructive) { log.clear() }
                    .disabled(log.sentences.isEmpty || log.isListening)
            }
            .padding(10)
        }
        .frame(minWidth: 480, minHeight: 300)
    }
}

private struct TranslatedRow: View {
    let sentence: TranslatedSentence
    let canEdit: Bool
    let retranslate: (String) -> Void
    @State private var draft: String?
    @State private var justCopied = false

    var body: some View {
        VStack(alignment: .leading, spacing: 4) {
            HStack(alignment: .top, spacing: 12) {
                source
                    .frame(maxWidth: .infinity, alignment: .topLeading)
                translation
                    .frame(maxWidth: .infinity, alignment: .topLeading)
            }
            if let note = sentence.note {
                Text(note).font(.caption).foregroundStyle(.secondary)
            }
        }
    }

    @ViewBuilder
    private var source: some View {
        if let draft {
            VStack(alignment: .leading, spacing: 6) {
                TextField("", text: Binding(get: { draft }, set: { self.draft = $0 }), axis: .vertical)
                    .textFieldStyle(.roundedBorder)
                    .onSubmit(submit)
                    .onExitCommand { self.draft = nil }
                HStack {
                    Button(tr("Translate again", "重新翻译"), action: submit)
                        .keyboardShortcut(.defaultAction)
                    Button(tr("Cancel", "取消")) { self.draft = nil }
                }
                .controlSize(.small)
            }
        } else {
            HStack(alignment: .top, spacing: 6) {
                Text(sentence.source).textSelection(.enabled)
                Spacer(minLength: 0)
                if sentence.retranslating {
                    ProgressView().controlSize(.small)
                } else {
                    Button { draft = sentence.source } label: { Image(systemName: "pencil") }
                        .buttonStyle(.plain)
                        .foregroundStyle(.secondary)
                        .disabled(!canEdit)
                        .help(canEdit ? tr("Correct this sentence and translate it again", "修改这句话并重新翻译")
                                      : tr("Stop listening to edit", "停止聆听后可编辑"))
                }
            }
        }
    }

    @ViewBuilder
    private var translation: some View {
        if let text = sentence.translation {
            HStack(alignment: .top, spacing: 6) {
                Text(text).textSelection(.enabled)
                Spacer(minLength: 0)
                Button { copy(text) } label: {
                    Image(systemName: justCopied ? "checkmark" : "doc.on.doc")
                }
                .buttonStyle(.plain)
                .foregroundStyle(justCopied ? Color.green : Color.secondary)
                .help(tr("Copy the translation", "复制译文"))
            }
        } else {
            Label(tr("Not translated", "未翻译"), systemImage: "exclamationmark.triangle.fill")
                .foregroundStyle(.orange)
        }
    }

    private func submit() {
        guard let draft, !draft.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty else { return }
        self.draft = nil
        retranslate(draft)
    }

    private func copy(_ text: String) {
        NSPasteboard.general.clearContents()
        NSPasteboard.general.setString(text, forType: .string)
        justCopied = true
        Task {
            try? await Task.sleep(for: .seconds(1.2))
            justCopied = false
        }
    }
}
