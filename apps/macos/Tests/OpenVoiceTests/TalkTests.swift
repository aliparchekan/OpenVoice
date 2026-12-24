import Foundation
import os
import Testing
@testable import OpenVoice

struct TalkTests {
    private func pcm(_ value: Int16, _ count: Int) -> Data {
        Array(repeating: value.littleEndian, count: count).withUnsafeBytes { Data($0) }
    }
    private func play(_ voice: inout VoiceQueue, _ count: Int) -> [Float] { (0..<count).map { _ in voice.next() } }

    @Test func theVoiceCountsOnlyWhatWasPlayed() {
        var voice = VoiceQueue()
        #expect(play(&voice, 10).allSatisfy { $0 == 0 } && voice.played == 0)
        voice.add(pcm(16384, 100))
        voice.add(pcm(-16384, 50))
        let heard = play(&voice, 200)
        #expect(voice.played == 150 && voice.isEmpty)
        #expect(heard[99] == 0.5 && heard[100] == -0.5 && heard[150] == 0)
    }

    /// Paused, it goes on far more quietly, so a cough over it is no hole in the sentence.
    @Test func aPauseTurnsTheVoiceDownAndLosesNothing() {
        var voice = VoiceQueue()
        voice.add(pcm(16384, 20000))
        _ = play(&voice, 200)
        voice.pause()
        #expect(abs(play(&voice, 4000).last! - 0.5 * VoiceQueue.quiet) < 0.01)
        voice.resume()
        #expect(abs(play(&voice, 4000).last! - 0.5) < 0.01)
        #expect(voice.played == 8200)
    }

    @Test func whatIsDroppedIsNotPlayed() {
        var voice = VoiceQueue()
        voice.add(pcm(16384, 1000))
        _ = play(&voice, 100)
        voice.pause()
        voice.drop()
        voice.add(pcm(8192, 10))
        _ = play(&voice, 500)
        #expect(voice.played == 110)
    }

    /// Muted, the host still gets sound of the same length, but silence.
    @Test func aMutedMicrophoneSendsSilence() {
        let shared = OSAllocatedUnfairLock(initialState: TalkAudio.Shared()), sent = OSAllocatedUnfairLock(initialState: [Data]())
        let microphone = TalkAudio.microphone(shared) { chunk in sent.withLock { $0.append(chunk) } }
        microphone(pcm(8192, 4))
        let level = shared.withLock { $0.micLevel }
        #expect(abs(level - 0.25) < 0.001)
        shared.withLock { $0.muted = true }
        microphone(pcm(8192, 4))
        let chunks = sent.withLock { $0 }
        #expect(chunks == [pcm(8192, 4), Data(count: 8)])
    }

    /// The host has its own turn rules when talking, so the app sends none.
    @Test @MainActor func talkingAsksForItAndSendsNoPauseLength() throws {
        func start(_ voice: TalkAudio?) throws -> [String: Any] {
            let session = HostListenSession(hostBaseURL: URL(string: "ws://127.0.0.1:9")!, mode: .respond, outputLanguage: nil,
                                            endSilenceMs: 1500, dictionary: [], speed: "fast", cleanUp: true, voice: voice) { _ in }
            defer { session.cancel() }
            return try #require(try JSONSerialization.jsonObject(with: Data(session.startMessage.utf8)) as? [String: Any])
        }
        let talking = try start(TalkAudio()), silent = try start(nil)
        #expect(talking["talk"] as? Bool == true && talking["vad"] == nil)
        #expect((talking["options"] as? [String: Any])?["mode"] as? String == "respond")
        #expect(silent["talk"] == nil && (silent["vad"] as? [String: Any])?["end_silence_ms"] as? Int == 1500)
    }

    /// The window after the host sent `messages`.
    @MainActor private func shown(_ messages: [String], _ transcript: TalkTranscript = TalkTranscript()) throws -> TalkTranscript {
        var transcript = transcript
        for message in messages {
            let object = try #require(try JSONSerialization.jsonObject(with: Data(message.utf8)) as? [String: Any])
            transcript.apply(try #require(TalkEvent(object)))
        }
        return transcript
    }

    @Test @MainActor func whatIsShownIsWhatIsSaid() throws {
        var talk = try shown([#"{"type":"speech_start","utterance":1,"start_ms":0}"#, #"{"type":"partial","utterance":1,"text":"What is"}"#])
        #expect(talk.mode(speaking: false) == .listening && talk.lines.map(\.text) == ["What is"] && talk.lines[0].live)
        talk = try shown([#"{"type":"speech_end","utterance":1}"#, #"{"type":"transcript","utterance":1,"raw":"What is the capital of France?"}"#,
                          #"{"type":"say","utterance":1,"text":"It is"}"#, #"{"type":"say","utterance":1,"text":"Paris."}"#,
                          #"{"type":"final","utterance":1,"result":{"raw":"What is the capital of France?","text":"It is Paris."}}"#], talk)
        #expect(talk.lines.map(\.text) == ["What is the capital of France?", "It is Paris."] && talk.lines.map(\.kind) == [.you, .agent])
        // `final` ends the text, not the voice.
        #expect(talk.mode(speaking: true) == .fast && talk.mode(speaking: false) == .ready)
    }

    /// The user went on after a short pause: the early answer makes way for the one to the whole question.
    @Test @MainActor func moreWordsReplaceTheEarlyAnswer() throws {
        let talk = try shown([#"{"type":"speech_start","utterance":1}"#, #"{"type":"transcript","utterance":1,"raw":"How do I"}"#,
                              #"{"type":"say","utterance":1,"text":"Do what?"}"#, #"{"type":"interrupted","utterance":1,"joined":true}"#,
                              #"{"type":"transcript","utterance":1,"raw":"How do I start a garden?"}"#,
                              #"{"type":"say","utterance":1,"text":"Pick a sunny spot."}"#])
        #expect(talk.lines.map(\.text) == ["How do I start a garden?", "Pick a sunny spot."])
        #expect(talk.lines.map(\.cut) == [false, false])
    }

    @Test @MainActor func anInterruptedAnswerSaysSoAndACoughLeavesNothing() throws {
        let talk = try shown([#"{"type":"transcript","utterance":1,"raw":"Tell me a story"}"#, #"{"type":"say","utterance":1,"text":"Once upon a time,"}"#,
                              #"{"type":"interrupted","utterance":2,"joined":false}"#, #"{"type":"transcript","utterance":2,"raw":"Stop."}"#,
                              #"{"type":"speech_start","utterance":3}"#, #"{"type":"partial","utterance":3,"text":"Hm"}"#,
                              #"{"type":"speech_dropped","utterance":3}"#])
        #expect(talk.lines.map(\.text) == ["Tell me a story", "Once upon a time,", "Stop."] && talk.lines.map(\.cut) == [false, true, false])
        #expect(!talk.hearing)
    }

    private let asked = [#"{"type":"transcript","utterance":1,"raw":"Remind me to call Sam"}"#,
                         #"{"type":"confirm","utterance":1,"id":"a","name":"create_reminder","arguments":{"title":"Call Sam"}}"#,
                         #"{"type":"say","utterance":1,"text":"Create reminder: Call Sam. Shall I go ahead?"}"#]

    /// An action is shown as done only when the host says the tool has worked.
    @Test @MainActor func anActionIsAskedShownAndThenDone() throws {
        var talk = try shown(asked)
        #expect(talk.question == .init(id: "a", turn: 1))
        talk = try shown([#"{"type":"speech_start","utterance":1}"#, #"{"type":"transcript","utterance":1,"raw":"Yes.","answer":"yes"}"#,
                          #"{"type":"tool","utterance":1,"name":"create_reminder","arguments":{"title":"Call Sam"}}"#], talk)
        let card = try #require(talk.lines.last)
        #expect(card.text == "Create reminder" && card.detail == "Call Sam" && card.kind == .action(ok: nil))
        #expect(talk.question == nil && talk.mode(speaking: false) == .deep)
        talk = try shown([#"{"type":"tool_done","utterance":1,"name":"create_reminder","ok":true}"#, #"{"type":"say","utterance":1,"text":"It is set."}"#], talk)
        #expect(talk.lines.map(\.text) == ["Remind me to call Sam", "Create reminder: Call Sam. Shall I go ahead?", "Yes.", "Create reminder", "It is set."])
        #expect(talk.lines[3].kind == .action(ok: true))
        let failed = try shown([#"{"type":"tool","utterance":1,"name":"create_reminder","arguments":{}}"#,
                                #"{"type":"tool_done","utterance":1,"name":"create_reminder","ok":false}"#], try shown(asked))
        #expect(failed.lines.last?.kind == .action(ok: false))
    }

    /// A click answers too; what the voice says next is below the question, not added to it.
    @Test @MainActor func aClickAnswersTheQuestion() throws {
        var talk = try shown(asked)
        talk.settled()
        #expect(talk.question == nil)
        talk = try shown([#"{"type":"say","utterance":1,"text":"It is set."}"#], talk)
        #expect(talk.lines.last?.text == "It is set." && talk.lines.count == 3)
    }

    /// Nobody answered in time: the host declines and goes on, and the buttons must not stay.
    @Test @MainActor func aQuestionNobodyAnsweredGoesAway() throws {
        let talk = try shown(asked + [#"{"type":"final","utterance":1,"result":{"raw":"Remind me to call Sam","text":"Okay, I won't."}}"#])
        #expect(talk.question == nil)
    }

    /// Words that cut the voice off come without a speech_start.
    @Test @MainActor func talkingOverTheVoiceShowsItIsListening() throws {
        var talk = try shown([#"{"type":"say","utterance":1,"text":"Once upon a time,"}"#, #"{"type":"interrupted","utterance":2,"joined":false}"#])
        #expect(talk.mode(speaking: false) == .listening)
        talk = try shown([#"{"type":"partial","utterance":2,"text":"Wait"}"#], talk)
        #expect(talk.mode(speaking: false) == .listening && talk.lines.last?.text == "Wait")
        talk = try shown([#"{"type":"speech_end","utterance":2}"#], talk)
        #expect(talk.mode(speaking: false) == .ready)
    }

    /// A failed turn takes its half-heard line with it, not the next turn's.
    @Test @MainActor func aFailedTurnLeavesNoLiveLine() throws {
        var talk = try shown([#"{"type":"speech_start","utterance":1}"#, #"{"type":"partial","utterance":1,"text":"What is"}"#,
                              #"{"type":"error","utterance":1,"error":{"message":"No answer."}}"#])
        #expect(talk.lines.map(\.text) == ["No answer."] && talk.step.isEmpty)
        talk = try shown([#"{"type":"partial","utterance":12,"text":"And then"}"#, #"{"type":"error","utterance":1,"error":{"message":"No voice."}}"#], talk)
        #expect(talk.lines.map(\.text) == ["No answer.", "And then", "No voice."])
    }

    /// With another speech model chosen, the one the talk needs can be missing without anything else saying so.
    @Test func theMissingModelIsNamed() {
        #expect(HostSupervisor.missingForTalk { $0 != SpeechModel.qwen.repo } == SpeechModel.qwen.name)
        #expect(HostSupervisor.missingForTalk { $0 != HostSupervisor.voiceModel } == "Qwen3 TTS 0.6B")
        #expect(HostSupervisor.missingForTalk { _ in true } == nil)
    }

    /// A lookup is only named under the mark: it is no action of the user's.
    @Test @MainActor func aLookupIsNoCard() throws {
        let talk = try shown([#"{"type":"tool","utterance":1,"name":"get_weather","arguments":{"location":"Paris"}}"#])
        #expect(talk.lines.isEmpty && !talk.step.isEmpty && talk.mode(speaking: false) == .deep)
    }

    /// The next talk counts from 1 again, and must not write into this one's lines.
    @Test @MainActor func aNewTalkStartsBelowTheLastOne() throws {
        var talk = try shown([#"{"type":"transcript","utterance":1,"raw":"Hi"}"#, #"{"type":"say","utterance":1,"text":"Hello."}"#,
                              #"{"type":"speech_start","utterance":2}"#])
        talk.ended(problem: "The host closed the session.")
        #expect(talk.lines.map(\.kind) == [.you, .agent, .problem] && !talk.hearing)
        talk = try shown([#"{"type":"transcript","utterance":1,"raw":"Again"}"#, #"{"type":"say","utterance":1,"text":"Yes?"}"#], talk)
        #expect(talk.lines.map(\.text) == ["Hi", "Hello.", "The host closed the session.", "Again", "Yes?"])
        #expect(Set(talk.lines.map(\.id)).count == 5)
    }

    @Test func aFailureOfTheWholeSessionIsNotATurns() {
        #expect(TalkEvent(["type": "error", "utterance": 1, "error": ["message": "No voice."]]) == .failed(1, "No voice."))
        #expect(TalkEvent(["type": "error", "error": ["message": "Gone."]]) == nil && TalkEvent(["type": "ready"]) == nil)
    }

    @Test func onlyAHostThatTalksIsAskedTo() {
        #expect(HostStatus.offersTalk(Data(#"{"listen":{"talk":true}}"#.utf8)))
        #expect(!HostStatus.offersTalk(Data(#"{"listen":{"talk":false}}"#.utf8)) && !HostStatus.offersTalk(Data(#"{"listen":{}}"#.utf8)))
    }

    /// While the talk window is on, one worker serves speech, text and voice; a stage the user sent elsewhere still goes there.
    @Test func oneWorkerServesTheTalk() {
        let silent = HostSupervisor.hostEnvironment(speech: .qwen, endpoints: [:])
        #expect(silent["OPENVOICE_TTS_URL"] == nil && silent["OPENVOICE_LABS"] == nil)
        let worker = "http://127.0.0.1:8107"
        let talking = HostSupervisor.hostEnvironment(speech: .qwen, talking: true, endpoints: ["OPENVOICE_LLM_URL": "https://mine"])
        #expect(talking["OPENVOICE_ASR_FAST_URL"] == worker && talking["OPENVOICE_TTS_URL"] == worker && talking["OPENVOICE_LABS"] == "1")
        #expect(talking["OPENVOICE_LLM_URL"] == "https://mine")
        // With Fast chosen no other speech server runs, so both speech routes go to the worker.
        let fast = HostSupervisor.hostEnvironment(speech: .qwen, fastOnly: true, talking: true, endpoints: [:])
        #expect(fast["OPENVOICE_ASR_URL"] == worker && fast["OPENVOICE_ASR_MODEL"] == HostSupervisor.fastName)
        #expect(talking["OPENVOICE_ASR_URL"] != worker)
    }

    @Test func whatTheWorkerTakesOverIsAsReadyAsTheWorker() {
        func server(_ service: HostSupervisor.Service) -> HostSupervisor.Service { HostSupervisor.server(of: service, carrying: true) }
        #expect(server(.asrFast) == .voice && server(.llm) == .voice && server(.asr) == .asr && server(.embed) == .embed)
        #expect(HostSupervisor.server(of: .llm, carrying: false) == .llm)
    }
}
