import Foundation
import os

/// The audio a listen session sent to the host (16 kHz mono PCM16: 32 bytes a
/// millisecond), in memory only, so a sentence the host failed on can be cut
/// out by its `start_ms` and `end_ms` and sent again (docs/reference.md,
/// "Never lose what the user said"). Gone when the session is.
final class SessionAudio: Sendable {
    static let bytesPerMs = 32
    /// shortcut: the latest 10 minutes (about 19 MB) are kept, so a sentence that began
    /// longer ago than that can't be cut out; enough while sentences end after a pause.
    static let defaultLimit = 10 * 60 * 1000 * bytesPerMs

    private struct State {
        var data = Data()
        /// Bytes dropped from the front, so offsets still count from the session's start.
        var dropped = 0
    }
    private let state = OSAllocatedUnfairLock(initialState: State())
    private let limit: Int

    init(limit: Int = SessionAudio.defaultLimit) {
        self.limit = limit
    }

    func append(_ chunk: Data) {
        state.withLock { state in
            state.data.append(chunk)
            // Trimmed a minute at a time (or a quarter of the limit, if smaller), not on every chunk.
            let excess = state.data.count - limit
            guard excess > min(60_000 * Self.bytesPerMs, limit / 4) else { return }
            state.data = Data(state.data.dropFirst(excess))
            state.dropped += excess
        }
    }

    /// The audio from `startMs` to `endMs` since the session began, or nil
    /// if it is no longer (or not yet) all kept.
    func slice(startMs: Int, endMs: Int) -> Data? {
        state.withLock { state in
            let start = startMs * Self.bytesPerMs - state.dropped
            let end = endMs * Self.bytesPerMs - state.dropped
            guard start >= 0, end > start, end <= state.data.count else { return nil }
            let base = state.data.startIndex
            return state.data.subdata(in: (base + start)..<(base + end))
        }
    }

    /// `pcm` as a WAV file, which `POST /v1/dictate` takes.
    static func wav(_ pcm: Data) -> Data {
        var file = Data()
        func text(_ s: String) { file.append(contentsOf: Array(s.utf8)) }
        func u32(_ v: UInt32) { withUnsafeBytes(of: v.littleEndian) { file.append(contentsOf: $0) } }
        func u16(_ v: UInt16) { withUnsafeBytes(of: v.littleEndian) { file.append(contentsOf: $0) } }
        text("RIFF"); u32(UInt32(36 + pcm.count)); text("WAVE")
        text("fmt "); u32(16); u16(1); u16(1); u32(16000); u32(32000); u16(2); u16(16)  // PCM, mono, 16 kHz, 16-bit
        text("data"); u32(UInt32(pcm.count))
        file.append(pcm)
        return file
    }
}
