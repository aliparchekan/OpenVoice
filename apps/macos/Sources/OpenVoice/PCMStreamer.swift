import AVFoundation

enum PCMStreamerError: LocalizedError {
    case noMicrophone
    case unsupportedFormat

    var errorDescription: String? {
        switch self {
        case .noMicrophone: return "No microphone is available."
        case .unsupportedFormat: return "The microphone's audio format can't be converted to 16 kHz mono."
        }
    }
}

/// Captures the microphone continuously as 16 kHz mono 16-bit PCM, the
/// format `/v1/listen` takes. It never pauses between sentences: the host's
/// voice detection finds them in the one stream.
@MainActor
final class PCMStreamer {
    private let engine = AVAudioEngine()

    /// `onChunk` runs on the audio thread, once per captured buffer
    /// (about 20 ms of audio).
    func start(onChunk: @escaping @Sendable (Data) -> Void) throws {
        let input = engine.inputNode
        try Self.tap(input, onChunk)
        engine.prepare()
        do {
            try engine.start()
        } catch {
            input.removeTap(onBus: 0)
            throw error
        }
    }

    func stop() {
        engine.inputNode.removeTap(onBus: 0)
        engine.stop()
    }

    /// Taps `input` as 16 kHz mono 16-bit; also for TalkAudio, whose voice processing may give several channels.
    static func tap(_ input: AVAudioInputNode, _ onChunk: @escaping @Sendable (Data) -> Void) throws {
        let format = input.outputFormat(forBus: 0)
        guard format.channelCount > 0, format.sampleRate > 0 else { throw PCMStreamerError.noMicrophone }
        let converter = try PCMConverter(from: format, firstChannelOnly: input.isVoiceProcessingEnabled)
        input.installTap(onBus: 0, bufferSize: 1024, format: format, block: tap(converter, onChunk))
    }

    /// Made outside the main actor on purpose: the tap runs on the audio
    /// thread, and a closure formed in a main-actor method would be
    /// main-actor isolated, which Swift 6 checks (and traps on) at run time.
    private nonisolated static func tap(
        _ converter: PCMConverter, _ onChunk: @escaping @Sendable (Data) -> Void
    ) -> AVAudioNodeTapBlock {
        { buffer, _ in
            if let data = converter.convert(buffer) { onChunk(data) }
        }
    }
}

/// Resamples one captured buffer at a time to 16 kHz mono Int16. Used only
/// by the tap, which the audio engine calls serially on its audio thread;
/// that is what makes the unchecked Sendable safe.
private final class PCMConverter: @unchecked Sendable {
    private let outputFormat: AVAudioFormat
    private let converter: AVAudioConverter

    /// `firstChannelOnly`: with voice processing, the cleaned voice is the first
    /// channel, and the rest must not be mixed in.
    init(from inputFormat: AVAudioFormat, firstChannelOnly: Bool) throws {
        guard let outputFormat = AVAudioFormat(commonFormat: .pcmFormatInt16, sampleRate: 16000, channels: 1, interleaved: true),
              let converter = AVAudioConverter(from: inputFormat, to: outputFormat) else {
            throw PCMStreamerError.unsupportedFormat
        }
        self.outputFormat = outputFormat
        self.converter = converter
        if firstChannelOnly, inputFormat.channelCount > 1 { converter.channelMap = [0] }
    }

    func convert(_ buffer: AVAudioPCMBuffer) -> Data? {
        let ratio = outputFormat.sampleRate / buffer.format.sampleRate
        let capacity = AVAudioFrameCount(Double(buffer.frameLength) * ratio) + 32
        guard let output = AVAudioPCMBuffer(pcmFormat: outputFormat, frameCapacity: capacity) else { return nil }

        // The input block runs synchronously inside convert(); it hands the
        // buffer over once, then reports that there is no more for now.
        nonisolated(unsafe) var consumed = false
        var error: NSError?
        converter.convert(to: output, error: &error) { _, status in
            if consumed {
                status.pointee = .noDataNow
                return nil
            }
            consumed = true
            status.pointee = .haveData
            return buffer
        }
        guard error == nil, let samples = output.int16ChannelData, output.frameLength > 0 else { return nil }
        return Data(bytes: samples[0], count: Int(output.frameLength) * MemoryLayout<Int16>.size)
    }
}
