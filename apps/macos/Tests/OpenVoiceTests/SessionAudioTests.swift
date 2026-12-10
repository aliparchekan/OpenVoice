import Foundation
import Testing
@testable import OpenVoice

struct SessionAudioTests {
    /// `ms` milliseconds of audio whose every byte is `value`.
    private func audio(_ ms: Int, _ value: UInt8) -> Data {
        Data(repeating: value, count: ms * SessionAudio.bytesPerMs)
    }

    @Test func aSentenceIsCutOutByTheHostsTimes() {
        let session = SessionAudio()
        session.append(audio(100, 1))
        session.append(audio(50, 2))
        session.append(audio(100, 3))
        // The host's start_ms and end_ms count from the first byte sent.
        #expect(session.slice(startMs: 100, endMs: 150) == audio(50, 2))
        #expect(session.slice(startMs: 90, endMs: 110) == audio(10, 1) + audio(10, 2))
        #expect(session.slice(startMs: 200, endMs: 300) == nil)  // not all sent yet
        #expect(session.slice(startMs: 50, endMs: 50) == nil)
    }

    @Test func oldAudioIsDroppedButTimesStillCountFromTheStart() {
        let session = SessionAudio(limit: 400 * SessionAudio.bytesPerMs)
        for value in UInt8(1)...UInt8(6) { session.append(audio(100, value)) }  // 600 ms: 200 over the limit
        #expect(session.slice(startMs: 0, endMs: 100) == nil)
        #expect(session.slice(startMs: 500, endMs: 600) == audio(100, 6))
        #expect(session.slice(startMs: 250, endMs: 350) == audio(50, 3) + audio(50, 4))
    }

    @Test func theWavHeaderSaysSixteenKilohertzMonoPCM16() {
        let pcm = audio(10, 7)
        let wav = SessionAudio.wav(pcm)
        let u32 = { (at: Int) in wav.subdata(in: at..<at + 4).withUnsafeBytes { $0.loadUnaligned(as: UInt32.self).littleEndian } }
        let u16 = { (at: Int) in wav.subdata(in: at..<at + 2).withUnsafeBytes { $0.loadUnaligned(as: UInt16.self).littleEndian } }
        #expect(String(decoding: wav.prefix(4), as: UTF8.self) == "RIFF" && u32(4) == UInt32(36 + pcm.count))
        #expect(u16(20) == 1 && u16(22) == 1 && u32(24) == 16000 && u16(34) == 16)  // PCM, mono, 16 kHz, 16-bit
        #expect(u32(40) == UInt32(pcm.count) && wav.suffix(pcm.count) == pcm && wav.count == 44 + pcm.count)
    }

    @Test func theRetrySendsTheAudioAndTheSessionsOptions() {
        let options = try! JSONSerialization.data(withJSONObject: ["mode": "translate", "output_language": "zh"])
        let body = FailedSentences.multipart(SentenceAudio(wav: Data("WAVDATA".utf8), options: options), boundary: "B")
        let text = String(decoding: body, as: UTF8.self)
        #expect(text.hasPrefix("--B\r\nContent-Disposition: form-data; name=\"options\"\r\n"))
        #expect(text.contains("\r\n\r\n" + String(decoding: options, as: UTF8.self) + "\r\n--B\r\n"))
        #expect(text.contains("name=\"audio\"; filename=\"sentence.wav\"\r\nContent-Type: audio/wav\r\n\r\nWAVDATA\r\n--B--"))
    }
}
