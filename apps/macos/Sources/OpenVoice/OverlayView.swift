import SwiftUI

enum OverlayContent: Equatable {
    case listening
    /// The sentence being spoken so far (the host's partial text).
    case live(String)
    case finishing
    /// A sentence, just pasted: what was heard and, in Translate, the
    /// translation that was pasted.
    case result(String, translation: String? = nil)
    case error(String)
    /// After I confirm: the session's text, waiting to be inserted, and how.
    case draft(String, hint: String)
}

@MainActor
final class OverlayState: ObservableObject {
    @Published var content: OverlayContent = .listening
    /// The running session's mode, shown next to the product name.
    @Published var mode: DictationMode?
    /// Whether the session is listening: the card then offers Stop,
    /// whatever it shows (a sentence just pasted, too).
    @Published var canStop = false
    /// What the Stop button does.
    var onStop: (@MainActor () -> Void)?
}

/// The card: fixed width, as tall as its content.
struct OverlayView: View {
    static let width: CGFloat = 400
    /// Transparent space around the card, inside the window, so the card's
    /// shadow is drawn whole. A window just the card's size cut the shadow
    /// off in a straight line past the rounded corners.
    static let shadowMargin: CGFloat = 24
    static let windowWidth: CGFloat = width + 2 * shadowMargin

    @ObservedObject var state: OverlayState
    @ObservedObject private var settings = AppSettings.shared

    var body: some View {
        VStack(alignment: .leading, spacing: 4) {
            HStack(spacing: 4) {
                BrandIconView(size: 12)
                Text("OpenVoice")
                if let mode = state.mode {
                    Text("· \(mode.label)")
                }
                if state.canStop, let onStop = state.onStop {
                    Spacer(minLength: 8)
                    Button(action: onStop) {
                        Label(tr("Stop", "停止"), systemImage: "stop.fill")
                    }
                    .controlSize(.small)
                    .foregroundStyle(.primary)
                    .help(tr("Stop listening (or tap the hotkey again, or press Esc)", "停止聆听（也可再按一次热键或按 Esc）"))
                }
            }
            .font(.caption2)
            .foregroundStyle(.secondary)
            content
        }
        .padding(16)
        .frame(width: Self.width, alignment: .leading)
        .background(.regularMaterial, in: RoundedRectangle(cornerRadius: 16, style: .continuous))
        .shadow(radius: 12)
        .padding(Self.shadowMargin)
    }

    @ViewBuilder
    private var content: some View {
        switch state.content {
        case .listening:
            row("mic.fill", tr("Listening…", "正在聆听…"), .accentColor)
        case .live(let text):
            row("mic.fill", text, .accentColor, lines: 6)
        case .finishing:
            row("waveform", tr("Finishing…", "正在完成…"), .accentColor)
        case .result(let text, let translation):
            VStack(alignment: .leading, spacing: 4) {
                Text(text)
                    .lineLimit(4)
                if let translation, !translation.isEmpty {
                    Text("→ \(translation)")
                        .foregroundStyle(.secondary)
                        .lineLimit(6)
                }
            }
            .frame(maxWidth: .infinity, alignment: .leading)
        case .error(let message):
            row("exclamationmark.triangle.fill", message, .red, lines: 4)
        case .draft(let text, let hint):
            VStack(alignment: .leading, spacing: 6) {
                Text(text)
                    .lineLimit(10)
                Text(hint)
                    .font(.caption)
                    .foregroundStyle(.secondary)
            }
            .frame(maxWidth: .infinity, alignment: .leading)
        }
    }

    private func row(_ icon: String, _ text: String, _ tint: Color, lines: Int = 2) -> some View {
        HStack(spacing: 10) {
            Image(systemName: icon)
                .foregroundStyle(tint)
                .font(.title2)
            Text(text)
                .lineLimit(lines)
        }
        .frame(maxWidth: .infinity, alignment: .leading)
    }
}
