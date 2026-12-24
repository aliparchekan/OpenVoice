import SwiftUI

/// The talk window: the product mark moving with the sound, what is going on,
/// and the conversation below it.
struct TalkView: View {
    @ObservedObject var chat: TalkChat
    @ObservedObject private var supervisor = HostSupervisor.shared
    @ObservedObject private var host = HostStatus.shared

    static let background = Color(red: 0.043, green: 0.051, blue: 0.071)
    private static let muted = Color(red: 0.54, green: 0.58, blue: 0.65)
    private static let border = Color(red: 0.14, green: 0.165, blue: 0.22)
    private static let red = Color(red: 0.94, green: 0.66, blue: 0.66)

    var body: some View {
        // The voice starts and stops on the audio thread: looked at as often as the mark is drawn.
        TimelineView(.animation(paused: !chat.isLive)) { time in
            let mode = chat.transcript.mode(speaking: chat.audio?.speaking ?? false)
            VStack(spacing: 0) {
                HStack {
                    Text("OpenVoice").fontWeight(.semibold)
                    Spacer()
                    if let began = chat.began {
                        Text(Self.clock(time.date.timeIntervalSince(began))).monospacedDigit().foregroundStyle(Self.muted)
                    }
                }
                .padding(.horizontal, 20)
                .padding(.top, 4)
                TalkMark(level: chat.audio?.level ?? 0, mode: mode, time: time.date)
                    .frame(width: 190, height: 190)
                    .padding(.top, 14)
                Text(Self.name(mode))
                    .font(.system(size: 12, weight: .semibold))
                    .kerning(4)
                    .textCase(.uppercase)
                    .foregroundStyle(Self.glow(mode).mix(with: .white, by: 0.4))
                    .padding(.top, 14)
                Text(chat.transcript.step.isEmpty ? " " : chat.transcript.step)
                    .font(.callout)
                    .foregroundStyle(Self.muted)
                    .lineLimit(2)
                    .multilineTextAlignment(.center)
                    .padding(.horizontal, 24)
                    .padding(.top, 4)
                TalkWords(lines: chat.transcript.lines)
                    .equatable()
                question
                controls
            }
            .foregroundStyle(Color(red: 0.906, green: 0.914, blue: 0.933))
            .background {
                ZStack {
                    Self.background
                    RadialGradient(colors: [Self.glow(mode).opacity(0.26), .clear], center: UnitPoint(x: 0.5, y: 0.25),
                                   startRadius: 0, endRadius: 360)
                        .animation(.easeInOut(duration: 0.8), value: mode)
                }
                .ignoresSafeArea()
            }
        }
        .frame(minWidth: 360, minHeight: 520)
        .preferredColorScheme(.dark)
    }

    @ViewBuilder private var question: some View {
        if chat.transcript.question != nil {
            HStack(spacing: 10) {
                Button(tr("Yes", "是")) { chat.answer(approve: true) }
                Button(tr("No", "否")) { chat.answer(approve: false) }
            }
            .buttonStyle(TalkButton(border: Self.border))
            .padding(.horizontal, 20)
            .padding(.vertical, 6)
        }
    }

    @ViewBuilder private var controls: some View {
        VStack(spacing: 10) {
            if chat.isLive {
                HStack(spacing: 16) {
                    round(chat.muted ? "mic.slash" : "mic", tr("Mute the microphone", "麦克风静音"), tint: chat.muted ? Self.red : nil) {
                        chat.muted.toggle()
                    }
                    .accessibilityAddTraits(chat.muted ? .isSelected : [])
                    round("phone.down.fill", tr("End the talk (Esc)", "结束对话（Esc）"),
                          fill: Color(red: 0.75, green: 0.21, blue: 0.31)) { chat.end() }
                        .keyboardShortcut(.cancelAction)
                }
            } else {
                if let problem = chat.problem {
                    Text(problem).font(.caption).foregroundStyle(Self.muted).multilineTextAlignment(.center)
                }
                HStack(spacing: 12) {
                    Button { chat.start() } label: {
                        Text(tr("Start talking", "开始对话"))
                            .fontWeight(.semibold)
                            .padding(.horizontal, 26)
                            .padding(.vertical, 11)
                            .background(LinearGradient(colors: [TalkMark.indigo, TalkMark.cyan], startPoint: .topLeading, endPoint: .bottomTrailing),
                                        in: Capsule())
                    }
                    .buttonStyle(.plain)
                    .keyboardShortcut(.defaultAction)
                    .disabled(chat.problem != nil)
                    .opacity(chat.problem == nil ? 1 : 0.45)
                    if !chat.transcript.lines.isEmpty {
                        Button(tr("Clear", "清空")) { chat.clear() }.buttonStyle(TalkButton(border: Self.border))
                    }
                }
            }
        }
        .padding(.horizontal, 20)
        .padding(.top, 8)
        .padding(.bottom, 20)
    }

    private func round(_ icon: String, _ label: String, tint: Color? = nil, fill: Color = Color(red: 0.09, green: 0.106, blue: 0.15),
                       action: @escaping () -> Void) -> some View {
        Button(action: action) {
            Image(systemName: icon)
                .font(.system(size: 18))
                .foregroundStyle(tint ?? .white)
                .frame(width: 50, height: 50)
                .background(fill, in: Circle())
                .overlay(Circle().strokeBorder(Self.border))
        }
        .buttonStyle(.plain)
        .help(label)
        .accessibilityLabel(label)
    }

    static func clock(_ seconds: TimeInterval) -> String {
        let s = max(0, Int(seconds))
        return "\(s / 60):" + String(format: "%02d", s % 60)
    }

    @MainActor static func name(_ mode: TalkTranscript.Mode) -> String {
        switch mode {
        case .ready: tr("Ready", "就绪")
        case .listening: tr("Listening", "聆听")
        case .fast: tr("Fast", "快答")
        case .deep: tr("Deep", "深思")
        }
    }

    static func glow(_ mode: TalkTranscript.Mode) -> Color {
        switch mode {
        case .ready: TalkMark.indigo
        case .listening: TalkMark.pink
        case .fast: TalkMark.cyan
        case .deep: Color(red: 0.545, green: 0.361, blue: 0.965)
        }
    }
}

private struct TalkButton: ButtonStyle {
    let border: Color
    func makeBody(configuration: Configuration) -> some View {
        configuration.label
            .padding(.horizontal, 16)
            .padding(.vertical, 8)
            .background(Color(red: 0.09, green: 0.106, blue: 0.15).opacity(configuration.isPressed ? 0.6 : 1), in: Capsule())
            .overlay(Capsule().strokeBorder(border))
    }
}

/// The words, newest at the bottom, fading out towards the mark. Equatable, so it is laid out again only when they change.
private struct TalkWords: View, Equatable {
    let lines: [TalkTranscript.Line]
    nonisolated static func == (a: Self, b: Self) -> Bool { a.lines == b.lines }

    var body: some View {
        ScrollView {
            VStack(alignment: .leading, spacing: 14) {
                ForEach(lines) { line in
                    row(line).frame(maxWidth: .infinity, alignment: line.kind == .you ? .trailing : .leading)
                }
            }
            .padding(.horizontal, 20)
            .padding(.top, 40)
            .padding(.bottom, 10)
        }
        .defaultScrollAnchor(.bottom)
        .mask(LinearGradient(stops: [.init(color: .clear, location: 0), .init(color: .black, location: 0.25)], startPoint: .top, endPoint: .bottom))
    }

    @ViewBuilder private func row(_ line: TalkTranscript.Line) -> some View {
        switch line.kind {
        case .you:
            Text(line.text.isEmpty ? "…" : line.text)
                .font(.system(size: 16))
                .foregroundStyle(.secondary)
                .multilineTextAlignment(.trailing)
                .opacity(line.live ? 0.6 : 1)
                .textSelection(.enabled)
                .padding(.leading, 40)
        case .agent:
            VStack(alignment: .leading, spacing: 4) {
                Text(line.text).font(.system(size: 16)).opacity(line.cut ? 0.6 : 1).textSelection(.enabled)
                if line.cut {
                    Text(tr("interrupted", "被打断"))
                        .font(.caption)
                        .foregroundStyle(TalkMark.pink)
                        .padding(.horizontal, 8)
                        .padding(.vertical, 1)
                        .overlay(Capsule().strokeBorder(TalkMark.pink.opacity(0.55)))
                }
            }
        case .note:
            Text(line.text).font(.callout).foregroundStyle(.secondary)
        case .problem:
            Text(line.text).font(.callout).foregroundStyle(Color(red: 0.94, green: 0.66, blue: 0.66))
        case .action(let ok):
            HStack(alignment: .top, spacing: 12) {
                Image(systemName: ok == nil ? "bolt" : ok == true ? "checkmark" : "xmark")
                    .foregroundStyle(ok == nil ? TalkMark.cyan : ok == true ? .green : .red)
                    .frame(width: 20)
                VStack(alignment: .leading, spacing: 2) {
                    Text(line.text).fontWeight(.semibold)
                    if !line.detail.isEmpty { Text(line.detail).font(.callout).foregroundStyle(.secondary) }
                    Text(ok == nil ? tr("Working on it…", "进行中…") : ok == true ? tr("Done", "已完成") : tr("It did not work", "没有成功"))
                        .font(.caption)
                        .foregroundStyle(ok == nil ? Color.secondary : ok == true ? .green : .red)
                }
            }
            .padding(12)
            .background(Color(red: 0.075, green: 0.09, blue: 0.133), in: RoundedRectangle(cornerRadius: 14))
            .overlay(RoundedRectangle(cornerRadius: 14).stroke(Color(red: 0.14, green: 0.165, blue: 0.22)))
            .accessibilityElement(children: .combine)
        }
    }
}

/// The product mark (docs/assets/openvoice-mark.svg) drawn here, so its three bars can move with the sound and its ring
/// can turn while Agent works. With Reduce Motion the ring stands still.
struct TalkMark: View {
    static let indigo = Color(red: 0.31, green: 0.275, blue: 0.898)
    static let cyan = Color(red: 0.024, green: 0.714, blue: 0.831)
    static let pink = Color(red: 0.925, green: 0.282, blue: 0.6)

    let level: Float
    let mode: TalkTranscript.Mode
    let time: Date
    @State private var smooth = Smooth()
    @Environment(\.accessibilityReduceMotion) private var still

    /// Up at once, down slowly.
    private final class Smooth {
        var level = 0.0
        func next(_ target: Double) -> Double {
            level += (target - level) * (target > level ? 0.5 : 0.12)
            return level
        }
    }

    var body: some View {
        Canvas { context, size in
            let level = smooth.next(min(1, Double(level) * 7)), t = time.timeIntervalSinceReferenceDate
            let scale = size.width / 256 * (0.88 + level * 0.06)
            context.translateBy(x: size.width / 2, y: size.height / 2)
            context.scaleBy(x: scale, y: scale)
            let glow = TalkView.glow(mode)
            let halo = 120 * (0.95 + level * 0.3)
            context.fill(Path(ellipseIn: CGRect(x: -halo, y: -halo, width: halo * 2, height: halo * 2)),
                         with: .radialGradient(Gradient(colors: [glow.opacity(0.2 + level * 0.35), .clear]), center: .zero, startRadius: 0, endRadius: halo))

            let colors = GraphicsContext.Shading.linearGradient(Gradient(colors: [Self.indigo, Self.cyan]),
                                                                startPoint: CGPoint(x: -88, y: -88), endPoint: CGPoint(x: 88, y: 88))
            var ring = context
            if mode == .deep && !still { ring.rotate(by: .degrees(t.truncatingRemainder(dividingBy: 2.8) / 2.8 * 360)) }
            // The mark's ring is open at the top right, where a pink trail runs to its dot.
            ring.stroke(Path { $0.addArc(center: .zero, radius: 84, startAngle: .degrees(10), endAngle: .degrees(290), clockwise: false) },
                        with: colors, style: StrokeStyle(lineWidth: 22, lineCap: .round))
            let trail = Path { path in
                // Out along the outer edge and back along the inner one, widening towards the dot.
                for step in Array(0...24) + Array((0...24).reversed()).map({ -$0 - 1 }) {
                    let part = Double(step < 0 ? -step - 1 : step) / 24, angle = (248 + part * 72) * .pi / 180
                    let r = 84 + (step < 0 ? -1 : 1) * part * 11
                    let point = CGPoint(x: r * cos(angle), y: r * sin(angle))
                    if step == 0 { path.move(to: point) } else { path.addLine(to: point) }
                }
            }
            ring.fill(trail, with: .linearGradient(Gradient(colors: [Self.pink.opacity(0), Self.pink]),
                                                   startPoint: CGPoint(x: -29, y: -80), endPoint: CGPoint(x: 64, y: -54)))
            ring.fill(Path(ellipseIn: CGRect(x: 64.35 - 17, y: -53.99 - 17, width: 34, height: 34)), with: .color(Self.pink))

            for (i, height) in [44.0, 88, 60].enumerated() {
                let wave = 0.5 + 0.5 * sin(t * 11 + Double(i) * 2.1)
                let busy = mode == .deep && !still ? 0.12 * sin(t * 3.8 + Double(i)) : 0
                let h = height * (0.55 + level * wave * 0.9 + busy)
                context.fill(Path(roundedRect: CGRect(x: -40 + Double(i) * 30, y: -h / 2, width: 20, height: h), cornerRadius: 10), with: colors)
            }
        }
        .accessibilityHidden(true)
    }
}

/// The Labs tab: what talking is, whether it is ready, and the window.
struct TalkTab: View {
    @ObservedObject private var supervisor = HostSupervisor.shared
    @ObservedObject private var host = HostStatus.shared
    @ObservedObject private var chat = TalkChat.shared

    var body: some View {
        VStack(spacing: 14) {
            BrandIconView(size: 72)
            Text(tr("Talk with Agent", "与 Agent 对话")).font(.title2.bold())
            Text(tr("It answers aloud, in a window of its own that stays over your other apps. Say something over it and it stops to listen. It asks before it does anything, and a spoken yes or no is enough.",
                    "它会在一个悬浮于其他应用之上的窗口里用语音回答。你一说话，它就停下来听。它做任何事之前都会询问，说“是”或“否”即可。"))
                .foregroundStyle(.secondary)
                .multilineTextAlignment(.center)
                .frame(maxWidth: 420)
            Button(tr("Open the talk window", "打开对话窗口")) { chat.open() }
                .controlSize(.large)
                .buttonStyle(.borderedProminent)
            if let problem = chat.problem {
                Label(problem, systemImage: "exclamationmark.circle").font(.callout).foregroundStyle(.orange)
            }
            Text(tr("Labs: experimental. English works best.", "实验功能，目前英文效果最好。")).font(.caption).foregroundStyle(.secondary)
        }
        .padding(30)
        .frame(maxWidth: .infinity, maxHeight: .infinity)
        .task { await host.refresh() }
    }
}
