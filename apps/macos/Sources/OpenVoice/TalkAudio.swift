import AVFoundation
import os

/// The voice waiting to be played: pieces in, samples out, on the audio
/// thread. Counts what was played, so the host knows what the user heard.
struct VoiceQueue {
    private var pieces: [[Float]] = []
    private var at = 0
    private var low = false
    private var gain: Float = 1
    /// Samples played over the whole session.
    private(set) var played = 0
    /// How far down "pause" turns the voice. Not to silence: most sounds over
    /// it are a key, a cough or the room, and it comes back a moment later;
    /// falling silent each time made it stutter.
    static let quiet: Float = 0.12

    var isEmpty: Bool { pieces.isEmpty }

    /// Adds 16-bit samples.
    mutating func add(_ pcm: Data) {
        let samples = pcm.withUnsafeBytes { raw in
            (0..<raw.count / 2).map { Float(Int16(littleEndian: raw.loadUnaligned(fromByteOffset: $0 * 2, as: Int16.self))) / 32768 }
        }
        if !samples.isEmpty { pieces.append(samples) }
    }

    mutating func pause() { low = true }
    mutating func resume() { low = false }
    /// Throws away what is still to be played.
    mutating func drop() {
        pieces = []
        at = 0
        low = false
    }

    mutating func next() -> Float {
        gain += ((low ? Self.quiet : 1) - gain) * 0.002  // about 20 ms down or up at 24 kHz, without a click
        guard let piece = pieces.first else { return 0 }
        let sample = piece[at] * gain
        at += 1
        played += 1
        if at == piece.count {
            pieces.removeFirst()
            at = 0
        }
        return sample
    }
}

/// The microphone and the Agent's voice in one engine, with Apple's voice
/// processing: it takes what this Mac plays out of what the microphone
/// hears, so the Agent doesn't answer itself on speakers.
@MainActor
final class TalkAudio {
    nonisolated static let sampleRate = 24000.0

    /// What the audio threads and the window share.
    struct Shared {
        var voice = VoiceQueue()
        var muted = false
        /// Loudness now, 0 to 1 (root mean square), for the window.
        var voiceLevel: Float = 0
        var micLevel: Float = 0
    }

    private let engine = AVAudioEngine()
    private let shared = OSAllocatedUnfairLock(initialState: Shared())
    private var reports: Task<Void, Never>?
    private var changes: NSObjectProtocol?

    /// `onChunk` gets the microphone as 16 kHz mono 16-bit PCM, on the audio
    /// thread; silence while muted, since the host needs the clock.
    /// `onPlayed` gets the milliseconds of voice played so far, about every
    /// 50 ms while it plays. `onStopped`: the microphone or speaker changed
    /// and the system stopped the audio.
    func start(onChunk: @escaping @Sendable (Data) -> Void, onPlayed: @escaping @MainActor (Double) -> Void,
               onStopped: @escaping @MainActor () -> Void) throws {
        let input = engine.inputNode
        try input.setVoiceProcessingEnabled(true)
        // Music and calls stay as loud as the system allows while the Agent talks.
        input.voiceProcessingOtherAudioDuckingConfiguration = .init(enableAdvancedDucking: false, duckingLevel: .min)
        guard let voice = AVAudioFormat(standardFormatWithSampleRate: Self.sampleRate, channels: 1) else { throw PCMStreamerError.unsupportedFormat }
        let source = Self.source(shared, voice)
        engine.attach(source)
        engine.connect(source, to: engine.mainMixerNode, format: voice)
        try PCMStreamer.tap(input, Self.microphone(shared, onChunk))
        engine.prepare()
        do {
            try engine.start()
        } catch {
            input.removeTap(onBus: 0)
            throw error
        }
        changes = NotificationCenter.default.addObserver(forName: .AVAudioEngineConfigurationChange, object: engine, queue: .main) { [weak self] _ in
            MainActor.assumeIsolated { if let self, !self.engine.isRunning { onStopped() } }
        }
        reports = Task { [shared] in
            var told = 0
            while !Task.isCancelled {
                let played = shared.withLock { $0.voice.played }
                if played != told {
                    told = played
                    onPlayed(Double(played) / Self.sampleRate * 1000)
                }
                try? await Task.sleep(for: .milliseconds(50))
            }
        }
    }

    func stop() {
        reports?.cancel()
        if let changes { NotificationCenter.default.removeObserver(changes) }
        changes = nil
        engine.inputNode.removeTap(onBus: 0)
        engine.stop()
    }

    // From any thread: the host's order must reach the voice without a wait for the main thread.
    nonisolated func play(_ pcm: Data) { shared.withLock { $0.voice.add(pcm) } }
    nonisolated func pause() { shared.withLock { $0.voice.pause() } }
    nonisolated func resume() { shared.withLock { $0.voice.resume() } }
    nonisolated func drop() { shared.withLock { $0.voice.drop() } }

    var muted: Bool {
        get { shared.withLock { $0.muted } }
        set { shared.withLock { $0.muted = newValue } }
    }
    /// The louder of the two sides now, and whether the voice is playing.
    var level: Float { shared.withLock { max($0.voiceLevel, $0.muted ? 0 : $0.micLevel) } }
    var speaking: Bool { shared.withLock { !$0.voice.isEmpty } }

    /// Made outside the main actor, as `source`: it runs on the audio thread (see PCMStreamer.tap).
    nonisolated static func microphone(_ shared: OSAllocatedUnfairLock<Shared>,
                                       _ onChunk: @escaping @Sendable (Data) -> Void) -> @Sendable (Data) -> Void {
        { chunk in
            let level = chunk.withUnsafeBytes { raw in
                let samples = raw.bindMemory(to: Int16.self)
                return sqrt(samples.reduce(Float(0)) { $0 + Float($1) * Float($1) } / Float(max(1, samples.count))) / 32768
            }
            let muted = shared.withLock { state in
                state.micLevel = level
                return state.muted
            }
            onChunk(muted ? Data(count: chunk.count) : chunk)
        }
    }

    private nonisolated static func source(_ shared: OSAllocatedUnfairLock<Shared>, _ format: AVAudioFormat) -> AVAudioSourceNode {
        AVAudioSourceNode(format: format) { silence, _, frames, output in
            guard let samples = UnsafeMutableAudioBufferListPointer(output).first?.mData?.assumingMemoryBound(to: Float.self) else { return noErr }
            // The other side holds the lock only to add a piece or set a flag.
            let quiet = shared.withLockUnchecked { state in
                let idle = state.voice.isEmpty
                var sum: Float = 0
                for frame in 0..<Int(frames) {
                    samples[frame] = state.voice.next()
                    sum += samples[frame] * samples[frame]
                }
                state.voiceLevel = sqrt(sum / Float(max(1, frames)))
                return idle
            }
            silence.pointee = ObjCBool(quiet)
            return noErr
        }
    }
}
