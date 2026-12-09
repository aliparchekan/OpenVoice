import SwiftUI

/// The Vocabulary tab: words the speech model should expect, with the
/// ways each tends to be misheard, and shortcuts that write something
/// longer (see Vocabulary).
struct VocabularyView: View {
    private enum Part: Hashable { case words, shortcuts }

    @ObservedObject private var vocabulary = Vocabulary.shared
    @ObservedObject private var settings = AppSettings.shared
    @State private var part = Part.words
    @State private var newWord = ""
    @State private var newSay = ""
    @State private var newWrite = ""

    var body: some View {
        VStack(alignment: .leading, spacing: 12) {
            Picker("", selection: $part) {
                Text(tr("Words", "词语")).tag(Part.words)
                Text(tr("Shortcuts", "快捷短语")).tag(Part.shortcuts)
            }
            .pickerStyle(.segmented)
            .labelsHidden()

            switch part {
            case .words: words
            case .shortcuts: shortcuts
            }
        }
        .padding(20)
        .frame(minWidth: 480, minHeight: 360)
    }

    @ViewBuilder private var words: some View {
        Text(tr("Add names, jargon, or abbreviations that are easy to mis-hear — they're sent to the recognition model as a vocabulary hint on every transcription. Under each word, list how it tends to be misheard, separated by commas, and the clean-up writes the word instead.",
                "添加人名、专业术语、缩写等容易被识别错的词，转写时会作为提示词发给识别模型，帮助它选对拼写。可在每个词下面填写它常被听错的样子（用逗号分隔），口语清理时会改写成这个词。"))
            .font(.callout)
            .foregroundStyle(.secondary)

        HStack {
            TextField(tr("Add a word…", "添加词语…"), text: $newWord)
                .textFieldStyle(.roundedBorder)
                .onSubmit(addWord)
            Button(tr("Add", "添加"), action: addWord)
                .disabled(!vocabulary.canAdd(newWord))
        }
        if let problem = vocabulary.problem(newWord) {
            Text(problem)
                .font(.caption)
                .foregroundStyle(.orange)
        }

        if vocabulary.words.isEmpty {
            empty(tr("No words yet", "暂无词条"), "text.book.closed", tr("Words you add will show up here.", "添加的词语会出现在这里。"))
        } else {
            // A button per row: List's .onDelete needs swipe-to-delete
            // (iOS only) or a selection binding, so on macOS nothing
            // could trigger it.
            List {
                ForEach(vocabulary.words, id: \.self) { word in
                    HStack(alignment: .firstTextBaseline) {
                        VStack(alignment: .leading, spacing: 2) {
                            Text(word)
                            AliasField(word: word, initial: (vocabulary.aliases[word] ?? []).joined(separator: ", "))
                        }
                        Spacer()
                        removeButton { vocabulary.remove(word) }
                    }
                }
            }
            .listStyle(.inset)
        }
    }

    @ViewBuilder private var shortcuts: some View {
        Text(tr("Say a short phrase and OpenVoice writes something longer: \"btw\" → \"by the way\", \"my email\" → your address. It applies whenever the phrase is heard as whole words, in any case; not in Agent.",
                "说一个短语，OpenVoice 会写出更长的内容：“btw” → “by the way”，“我的邮箱” → 你的地址。只要听到完整的这个短语（不分大小写）就会替换；Agent 中不使用。"))
            .font(.callout)
            .foregroundStyle(.secondary)

        HStack {
            TextField(tr("When I say…", "当我说…"), text: $newSay)
                .textFieldStyle(.roundedBorder)
                .frame(maxWidth: 160)
            TextField(tr("write…", "就写…"), text: $newWrite)
                .textFieldStyle(.roundedBorder)
                .onSubmit(addShortcut)
            Button(tr("Add", "添加"), action: addShortcut)
                .disabled(shortcutProblem != nil)
        }
        if !newSay.isEmpty || !newWrite.isEmpty, let problem = shortcutProblem {
            Text(problem)
                .font(.caption)
                .foregroundStyle(.orange)
        }

        if vocabulary.replacements.isEmpty {
            empty(tr("No shortcuts yet", "暂无快捷短语"), "text.badge.plus",
                  tr("Shortcuts you add will show up here.", "添加的快捷短语会出现在这里。"))
        } else {
            List {
                ForEach(vocabulary.replacements, id: \.self) { replacement in
                    HStack {
                        Text(replacement.say).bold()
                        Image(systemName: "arrow.right").foregroundStyle(.secondary)
                        Text(replacement.write).lineLimit(2)
                        Spacer()
                        removeButton { vocabulary.removeReplacement(replacement) }
                    }
                }
            }
            .listStyle(.inset)
        }
    }

    private var shortcutProblem: String? {
        Vocabulary.replacementProblem(say: newSay, write: newWrite, taken: vocabulary.replacements)
    }

    private func empty(_ title: String, _ icon: String, _ detail: String) -> some View {
        ContentUnavailableView(title, systemImage: icon, description: Text(detail))
            .frame(maxWidth: .infinity, maxHeight: .infinity)
    }

    private func removeButton(_ action: @escaping () -> Void) -> some View {
        Button(action: action) { Image(systemName: "minus.circle") }
            .buttonStyle(.plain)
            .foregroundStyle(.secondary)
            .help(tr("Remove", "删除"))
    }

    /// Clears the field only once the word is in: one that can't be added
    /// stays, with the reason under it.
    private func addWord() {
        guard vocabulary.canAdd(newWord) else { return }
        vocabulary.add(newWord)
        newWord = ""
    }

    private func addShortcut() {
        guard shortcutProblem == nil else { return }
        vocabulary.addReplacement(say: newSay, write: newWrite)
        newSay = ""
        newWrite = ""
    }
}

/// A word's aliases, edited as one line and saved on Return or when the
/// field loses focus: saving each keystroke would drop a comma as it is typed.
private struct AliasField: View {
    let word: String
    @State var initial: String
    @FocusState private var focused: Bool

    var body: some View {
        TextField(tr("Also heard as… (commas between)", "也常被听成…（用逗号分隔）"), text: $initial)
            .textFieldStyle(.plain)
            .font(.caption)
            .foregroundStyle(.secondary)
            .focused($focused)
            .onSubmit(save)
            .onChange(of: focused) { _, now in if !now { save() } }
    }

    private func save() {
        Vocabulary.shared.setAliases(initial, for: word)
        initial = (Vocabulary.shared.aliases[word] ?? []).joined(separator: ", ")
    }
}
