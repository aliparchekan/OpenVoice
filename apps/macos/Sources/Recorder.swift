import AVFoundation

/// Records the default microphone to 16 kHz mono PCM16 (the contract's preferred audio), held in memory only.
/// Capture pattern from the eye-voice helper (workswarm-eye-voice/gaze_selection/native/Voice.swift): AVAudioEngine input tap.
final class Recorder {
    static let sampleRate = 16_000.0
    private var engine: AVAudioEngine?
    private var converter: AVAudioConverter?
    private let lock = NSLock()
    private var pcm = Data()
    private let target = AVAudioFormat(commonFormat: .pcmFormatInt16, sampleRate: Recorder.sampleRate, channels: 1, interleaved: true)!

    var isRecording: Bool { engine != nil }

    func start() throws {
        guard engine == nil else { return }
        let engine = AVAudioEngine()
        let input = engine.inputNode
        let format = input.outputFormat(forBus: 0)
        guard format.sampleRate > 0, format.channelCount > 0 else { throw RecorderError.noMicrophone }
        guard let converter = AVAudioConverter(from: format, to: target) else { throw RecorderError.noMicrophone }
        lock.lock(); pcm = Data(); lock.unlock()
        input.installTap(onBus: 0, bufferSize: 4096, format: format) { [weak self] buffer, _ in self?.append(buffer, converter) }
        try engine.start()
        self.engine = engine
        self.converter = converter
    }

    /// Stops and returns a WAV file of everything recorded.
    func stop() -> Data {
        engine?.stop()
        engine?.inputNode.removeTap(onBus: 0)
        engine = nil
        converter = nil
        lock.lock(); defer { lock.unlock() }
        return Recorder.wav(pcm16: pcm, sampleRate: Int(Recorder.sampleRate))
    }

    private func append(_ buffer: AVAudioPCMBuffer, _ converter: AVAudioConverter) {
        let ratio = target.sampleRate / buffer.format.sampleRate
        guard let out = AVAudioPCMBuffer(pcmFormat: target, frameCapacity: AVAudioFrameCount(Double(buffer.frameLength) * ratio) + 32) else { return }
        var fed = false
        var error: NSError?
        converter.convert(to: out, error: &error) { _, status in
            if fed { status.pointee = .noDataNow; return nil }
            fed = true
            status.pointee = .haveData
            return buffer
        }
        guard error == nil, let samples = out.int16ChannelData else { return }
        let bytes = Data(bytes: samples[0], count: Int(out.frameLength) * 2)
        lock.lock(); pcm.append(bytes); lock.unlock()
    }

    static func wav(pcm16: Data, sampleRate: Int) -> Data {
        func le<T: FixedWidthInteger>(_ v: T) -> Data { withUnsafeBytes(of: v.littleEndian) { Data($0) } }
        var d = Data("RIFF".utf8)
        d += le(UInt32(36 + pcm16.count)) + Data("WAVEfmt ".utf8)
        d += le(UInt32(16)) + le(UInt16(1)) + le(UInt16(1))            // PCM, mono
        d += le(UInt32(sampleRate)) + le(UInt32(sampleRate * 2))        // byte rate
        d += le(UInt16(2)) + le(UInt16(16)) + Data("data".utf8)         // block align, bits
        d += le(UInt32(pcm16.count)) + pcm16
        return d
    }
}

enum RecorderError: Error, CustomStringConvertible {
    case noMicrophone
    var description: String { "No usable microphone input" }
}
