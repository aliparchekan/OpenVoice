// Segmenter and level detector tuning follow host/sessions/vad.py. Only real
// input bytes contribute to the session clock and to audio submitted for
// recognition.
use super::silero::Silero;

const CHUNK: usize = 1024;
const PRE_ROLL: usize = 8;
pub(super) const ONSET: usize = 3;
const MIN_SPEECH: usize = 6;
// Silero probabilities: hysteresis keeps a span open through softer speech.
pub(super) const START_PROB: f32 = 0.5;
pub(super) const END_PROB: f32 = 0.35;

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Model {
    Level,
    Silero,
}

enum Detector {
    Level(Scorer),
    Silero(Box<Silero>),
}

impl Detector {
    fn speech(&mut self, chunk: &[u8], active: bool) -> bool {
        match self {
            Self::Level(scorer) => scorer.loud(chunk),
            Self::Silero(model) => {
                model.probability(chunk) >= if active { END_PROB } else { START_PROB }
            }
        }
    }
}

struct Scorer {
    noise: f64,
}

impl Scorer {
    fn loud(&mut self, chunk: &[u8]) -> bool {
        let energy: i64 = chunk
            .as_chunks::<2>()
            .0
            .iter()
            .map(|&s| {
                let sample = i64::from(i16::from_le_bytes(s));
                sample * sample
            })
            .sum();
        // A fixed denominator implicitly zero-pads the last incomplete chunk.
        let rms = (energy as f64 / (CHUNK / 2) as f64).sqrt() / 32768.0;
        if rms < 0.015_f64.max(3.0 * self.noise) {
            self.noise = 0.95 * self.noise + 0.05 * rms;
            false
        } else {
            true
        }
    }
}

#[derive(Debug, PartialEq)]
pub(super) enum Boundary {
    Start {
        n: usize,
        start_ms: usize,
    },
    Finish {
        n: usize,
        start_ms: usize,
        end_ms: usize,
        pcm: Option<Vec<u8>>,
    },
}

pub(super) struct Segmenter {
    detector: Detector,
    end_chunks: usize,
    // As Python: min(30, max_audio_seconds) seconds of 32 ms chunks.
    max_chunks: usize,
    tail: Vec<u8>,
    fed: usize,
    n: usize,
    // Before onset this holds only the rolling window (including onset).
    audio: Vec<u8>,
    active: bool,
    speech: usize,
    quiet: usize,
}

impl Segmenter {
    pub(super) fn new(model: Model, end_ms: usize, seconds: usize) -> Self {
        let detector = match model {
            Model::Level => Detector::Level(Scorer { noise: 0.005 }),
            Model::Silero => Detector::Silero(Box::new(Silero::new())),
        };
        Self {
            detector,
            end_chunks: end_ms / 32,
            max_chunks: seconds.min(30) * 1000 / 32,
            tail: Vec::new(),
            fed: 0,
            n: 0,
            audio: Vec::new(),
            active: false,
            speech: 0,
            quiet: 0,
        }
    }

    /// The open span's number and audio so far, pre-roll included.
    pub(super) fn open(&self) -> Option<(usize, &[u8])> {
        self.active.then_some((self.n, &self.audio[..]))
    }

    pub(super) fn feed(&mut self, bytes: &[u8]) -> Vec<Boundary> {
        let mut input = std::mem::take(&mut self.tail);
        input.extend_from_slice(bytes);
        let (chunks, remainder) = input.as_chunks::<CHUNK>();
        let mut events = Vec::new();
        for chunk in chunks {
            self.step(chunk, &mut events);
        }
        let consumed = input.len() - remainder.len();
        input.drain(..consumed);
        self.tail = input;
        events
    }

    pub(super) fn stop(&mut self) -> Vec<Boundary> {
        let mut events = Vec::new();
        if !self.tail.is_empty() {
            let tail = std::mem::take(&mut self.tail);
            self.step(&tail, &mut events);
        }
        if self.active {
            self.finish(&mut events);
        }
        events
    }

    fn step(&mut self, chunk: &[u8], events: &mut Vec<Boundary>) {
        self.fed += chunk.len();
        let loud = self.detector.speech(chunk, self.active);
        if !self.active && self.audio.len() == PRE_ROLL * CHUNK {
            self.audio.drain(..CHUNK);
        }
        self.audio.extend_from_slice(chunk);
        if loud {
            self.speech += 1;
            self.quiet = 0;
        } else if self.active {
            self.quiet += 1;
        } else {
            self.speech = 0;
        }
        if !self.active && self.speech == ONSET {
            self.active = true;
            self.n += 1;
            events.push(Boundary::Start {
                n: self.n,
                start_ms: self.start_ms(),
            });
        }
        if self.active
            && (self.quiet >= self.end_chunks || self.audio.len() >= self.max_chunks * CHUNK)
        {
            self.finish(events);
        }
    }

    fn start_ms(&self) -> usize {
        (self.fed - self.audio.len()) / 32
    }

    fn finish(&mut self, events: &mut Vec<Boundary>) {
        let start_ms = self.start_ms();
        let audio = std::mem::take(&mut self.audio);
        events.push(Boundary::Finish {
            n: self.n,
            start_ms,
            end_ms: self.fed / 32,
            pcm: (self.speech >= MIN_SPEECH).then_some(audio),
        });
        self.active = false;
        self.speech = 0;
        self.quiet = 0;
    }
}

/// Push-to-talk: every byte is speech, as in Python's `model == "off"`
/// segmenter. A span opens with the first byte and ends at stop, or at the
/// span cap, where the next byte opens a contiguous one. Nothing is dropped.
pub(super) struct Press {
    // As Python: max_audio_seconds of 32 ms chunks, in bytes.
    max_span: usize,
    audio: Vec<u8>,
    fed: usize,
    n: usize,
}

impl Press {
    pub(super) fn new(seconds: usize) -> Self {
        Self {
            max_span: seconds * 1000 / 32 * CHUNK,
            audio: Vec::new(),
            fed: 0,
            n: 0,
        }
    }

    pub(super) fn open(&self) -> Option<(usize, &[u8])> {
        (!self.audio.is_empty()).then_some((self.n, &self.audio[..]))
    }

    pub(super) fn feed(&mut self, mut bytes: &[u8]) -> Vec<Boundary> {
        let mut events = Vec::new();
        while !bytes.is_empty() {
            if self.audio.is_empty() {
                self.n += 1;
                events.push(Boundary::Start {
                    n: self.n,
                    start_ms: self.fed / 32,
                });
            }
            let take = (self.max_span - self.audio.len()).min(bytes.len());
            self.audio.extend_from_slice(&bytes[..take]);
            self.fed += take;
            bytes = &bytes[take..];
            if self.audio.len() == self.max_span {
                self.finish(&mut events);
            }
        }
        events
    }

    pub(super) fn stop(&mut self) -> Vec<Boundary> {
        let mut events = Vec::new();
        if !self.audio.is_empty() {
            self.finish(&mut events);
        }
        events
    }

    fn finish(&mut self, events: &mut Vec<Boundary>) {
        let audio = std::mem::take(&mut self.audio);
        events.push(Boundary::Finish {
            n: self.n,
            start_ms: (self.fed - audio.len()) / 32,
            end_ms: self.fed / 32,
            pcm: Some(audio),
        });
    }
}

/// Python's `vad.pieces`: a long recording cut into pieces of up to about
/// 15 s, in the middle of pauses the detector hears, so nothing is dropped:
/// the pieces join back into `pcm`. A piece is longer when one utterance is,
/// up to the segmenter's 30 s, where it is cut mid-speech, and when it holds
/// up to half of a long pause on each side. The whole recording when the
/// detector hears no pause.
pub(super) fn pieces(pcm: &[u8], model: Model) -> Vec<&[u8]> {
    const LONGEST: usize = 15 * 32000;
    let mut seg = Segmenter::new(model, 512, 30);
    let (mut cuts, mut pause) = (Vec::new(), None);
    for (i, chunk) in pcm.as_chunks::<CHUNK>().0.iter().enumerate() {
        let at = (i + 1) * CHUNK;
        for event in seg.feed(chunk) {
            match event {
                // Cut short at 30 s: no pause to cut in, unless quiet
                // follows: then the cut moves to its middle.
                Boundary::Finish {
                    pcm: Some(audio), ..
                } if audio.len() >= seg.max_chunks * CHUNK => {
                    cuts.push(at);
                    pause = Some(at);
                }
                // Where the quiet that ended it began.
                Boundary::Finish { pcm: Some(_), .. } => pause = Some(at - seg.end_chunks * CHUNK),
                Boundary::Finish { pcm: None, .. } => {}
                Boundary::Start { .. } => {
                    if let Some(pause) = pause.take() {
                        // Where the loud run that started it began.
                        let speech = pause.max(at - ONSET * CHUNK);
                        // The 30 s cut: both would make a piece of the
                        // quiet between them.
                        if cuts.last() == Some(&pause) {
                            cuts.pop();
                        }
                        // Both are whole chunks, so this stays on a sample.
                        cuts.push((pause + speech) / 2);
                    }
                }
            }
        }
    }
    cuts.push(pcm.len());
    let (mut out, mut start, mut last) = (Vec::new(), 0, 0);
    for cut in cuts {
        if cut - start > LONGEST && last > start {
            out.push(&pcm[start..last]);
            start = last;
        }
        last = cut;
    }
    out.push(&pcm[start..]);
    out
}

#[cfg(test)]
mod tests {
    use super::{Boundary::*, *};

    // The contract runner's OPENVOICE_MAX_AUDIO_SECONDS: 93 chunks (2,976 ms).
    const SECONDS: usize = 3;
    const MAX_SPAN: usize = SECONDS * 1000 / 32 * CHUNK;

    fn pcm(sample: i16, count: usize) -> Vec<u8> {
        sample.to_le_bytes().repeat(count * CHUNK / 2)
    }

    #[test]
    fn signed_rms_floor_and_quiet_only_adaptation() {
        let mut scorer = Scorer { noise: 0.005 };
        for sample in [i16::MIN, i16::MAX, -492, 492] {
            assert!(scorer.loud(&pcm(sample, 1)));
        }
        assert_eq!(scorer.noise, 0.005);
        for _ in 0..50 {
            assert!(!scorer.loud(&pcm(400, 1)));
        }
        assert!(!scorer.loud(&pcm(900, 1)));
        assert!(scorer.loud(&pcm(1300, 1)));
        assert!(!scorer.loud(&1000i16.to_le_bytes()));
    }

    #[test]
    fn consecutive_onset_and_quiet_with_interrupted_runs() {
        let mut level = Segmenter::new(Model::Level, 200, SECONDS);
        let loud = pcm(-6000, 1);
        let quiet = pcm(0, 1);
        for chunk in [&loud, &loud, &quiet, &loud, &loud] {
            assert!(level.feed(chunk).is_empty());
        }
        assert_eq!(level.feed(&loud), [Start { n: 1, start_ms: 0 }]);
        assert!(level.feed(&quiet.repeat(5)).is_empty());
        assert!(level.feed(&loud).is_empty());
        assert!(level.feed(&quiet.repeat(5)).is_empty());
        assert_eq!(
            level.feed(&quiet),
            [Finish {
                n: 1,
                start_ms: 0,
                end_ms: 576,
                pcm: None
            }]
        );
        assert!(level.stop().is_empty());
    }

    #[test]
    fn packetization_does_not_change_preroll_endpoint_or_tail() {
        let input = [
            pcm(0, 12),
            pcm(5000, 6),
            pcm(0, 16),
            pcm(-8000, 5),
            pcm(7000, 1)[..514].to_vec(),
        ]
        .concat();
        for size in [2, 78, 1024, 1030, input.len()] {
            let mut level = Segmenter::new(Model::Level, 512, SECONDS);
            let mut events: Vec<_> = input
                .chunks(size)
                .flat_map(|part| level.feed(part))
                .collect();
            events.extend(level.stop());
            assert_eq!(
                events,
                [
                    Start {
                        n: 1,
                        start_ms: 224
                    },
                    Finish {
                        n: 1,
                        start_ms: 224,
                        end_ms: 1088,
                        pcm: Some(input[7 * CHUNK..34 * CHUNK].to_vec())
                    },
                    Start {
                        n: 2,
                        start_ms: 1088
                    },
                    Finish {
                        n: 2,
                        start_ms: 1088,
                        end_ms: 1264,
                        pcm: Some(input[34 * CHUNK..].to_vec())
                    },
                ]
            );
        }
    }

    #[test]
    fn final_partial_can_open_and_drop_or_end_without_double_flush() {
        let mut level = Segmenter::new(Model::Level, 512, SECONDS);
        assert!(level.feed(&pcm(6000, 3)[..CHUNK * 2 + 512]).is_empty());
        assert_eq!(
            level.stop(),
            [
                Start { n: 1, start_ms: 0 },
                Finish {
                    n: 1,
                    start_ms: 0,
                    end_ms: 80,
                    pcm: None
                }
            ]
        );
        let mut level = Segmenter::new(Model::Level, 512, SECONDS);
        let input = [pcm(6000, 6), pcm(0, 15), vec![0; 2]].concat();
        assert_eq!(level.feed(&input), [Start { n: 1, start_ms: 0 }]);
        assert_eq!(
            level.stop(),
            [Finish {
                n: 1,
                start_ms: 0,
                end_ms: 672,
                pcm: Some(input)
            }]
        );
    }

    #[test]
    fn silero_ignores_silence_and_segments_a_voiced_span() {
        let mut silero = Segmenter::new(Model::Silero, 200, SECONDS);
        assert!(silero.feed(&vec![0; 32000]).is_empty());
        assert!(silero.stop().is_empty());

        // Voiced chunks 4..12 score about 0.9 (see silero.rs), so onset
        // comes on chunk 6 with all seven chunks so far as pre-roll.
        let input = [
            crate::listen::silero::tests::signal(16),
            vec![0; 10 * CHUNK],
        ]
        .concat();
        let mut silero = Segmenter::new(Model::Silero, 200, SECONDS);
        let mut events = Vec::new();
        for part in input.chunks(3000) {
            events.extend(silero.feed(part));
        }
        events.extend(silero.stop());
        let [
            Start { n: 1, start_ms: 0 },
            Finish {
                n: 1,
                start_ms: 0,
                end_ms,
                pcm: Some(audio),
            },
        ] = &events[..]
        else {
            panic!("unexpected events {events:?}");
        };
        assert!((12 * 32..input.len() / 32).contains(end_ms), "{end_ms}");
        assert_eq!(audio[..], input[..end_ms * 32]);
    }

    #[test]
    fn press_cuts_at_the_span_cap_into_contiguous_utterances() {
        let input: Vec<u8> = (0..100_000u32).map(|i| (i % 251) as u8).collect();
        for size in [2, 1000, 64_000] {
            let mut press = Press::new(SECONDS);
            let mut events: Vec<_> = input[..96_000]
                .chunks(size)
                .flat_map(|part| press.feed(part))
                .collect();
            events.extend(press.stop());
            assert_eq!(
                events,
                [
                    Start { n: 1, start_ms: 0 },
                    Finish {
                        n: 1,
                        start_ms: 0,
                        end_ms: 2976,
                        pcm: Some(input[..MAX_SPAN].to_vec())
                    },
                    Start {
                        n: 2,
                        start_ms: 2976
                    },
                    Finish {
                        n: 2,
                        start_ms: 2976,
                        end_ms: 3000,
                        pcm: Some(input[MAX_SPAN..96_000].to_vec())
                    },
                ]
            );
        }
    }

    #[test]
    fn press_exactly_at_the_cap_ends_once_and_stop_adds_nothing() {
        let mut press = Press::new(SECONDS);
        assert_eq!(press.feed(&[1; 64_000]), [Start { n: 1, start_ms: 0 }]);
        assert_eq!(press.open().map(|(n, a)| (n, a.len())), Some((1, 64_000)));
        let events = press.feed(&[1; MAX_SPAN - 64_000]);
        assert!(matches!(
            &events[..],
            [Finish {
                n: 1,
                end_ms: 2976,
                ..
            }]
        ));
        assert!(press.open().is_none());
        assert!(press.stop().is_empty());
        assert!(Press::new(SECONDS).stop().is_empty());
    }

    // Python's `talk` and its tests of `pieces` (host/sessions/test_vad.py),
    // with the level detector: (seconds, loud) stretches of 16 kHz PCM.
    type Talk = [(f64, bool)];

    fn talk(parts: &Talk) -> Vec<u8> {
        parts
            .iter()
            .flat_map(|&(seconds, loud)| {
                let sample: i16 = if loud { 7000 } else { 0 };
                sample.to_le_bytes().repeat((16000.0 * seconds) as usize)
            })
            .collect()
    }

    /// The pieces' lengths in whole seconds, after checking they join back.
    fn seconds(pcm: &[u8]) -> Vec<usize> {
        let out = pieces(pcm, Model::Level);
        assert_eq!(out.concat(), pcm, "nothing is dropped");
        out.iter()
            .map(|p| (p.len() as f64 / 32000.0).round() as usize)
            .collect()
    }

    #[test]
    fn pieces_keep_all_the_audio_and_cut_in_the_middle_of_pauses() {
        let pcm = talk(&[
            (10.0, true),
            (1.0, false),
            (10.0, true),
            (1.0, false),
            (10.0, true),
        ]);
        let out = pieces(&pcm, Model::Level);
        assert_eq!(out.concat(), pcm);
        assert_eq!(out.len(), 3);
        for piece in &out[..2] {
            assert!((piece.len() as f64 / 32000.0 - 10.7).abs() < 0.5);
            assert_eq!(piece.len() % 2, 0, "a cut stays on a sample");
        }
    }

    #[test]
    fn pieces_cut_a_recording_that_ends_mid_speech() {
        for s in [10.0, 20.0] {
            let pcm = talk(&[(s, true), (1.0, false), (s, true)]);
            assert_eq!(seconds(&pcm).len(), 2);
        }
    }

    // The quiet is kept, so a long pause makes long pieces (#284, #322).
    #[test]
    fn pieces_hold_up_to_half_of_a_long_pause_on_each_side() {
        let pcm = talk(&[(5.0, true), (120.0, false), (5.0, true)]);
        assert_eq!(seconds(&pcm), [65, 65]);
        let pcm = talk(&[
            (5.0, true),
            (120.0, false),
            (5.0, true),
            (120.0, false),
            (5.0, true),
        ]);
        assert_eq!(seconds(&pcm), [65, 125, 65]);
    }

    // In the middle of the quiet after it, not at 30 s too: the quiet
    // between would be a piece of its own (#322).
    #[test]
    fn pieces_cut_once_after_a_30_s_utterance() {
        let cases: [(&Talk, &[usize]); 4] = [
            (&[(30.0, true), (120.0, false), (5.0, true)], &[90, 65]),
            (&[(30.0, true), (0.3, false), (20.0, true)], &[30, 20]),
            // No speech follows: cut at 30 s.
            (&[(30.0, true), (120.0, false)], &[30, 120]),
            // Nor any quiet.
            (&[(50.0, true)], &[30, 20]),
        ];
        for (parts, expected) in cases {
            assert_eq!(seconds(&talk(parts)), expected);
        }
    }

    #[test]
    fn pieces_without_a_pause_is_the_whole_recording() {
        let pcm = talk(&[(12.0, true)]);
        assert_eq!(pieces(&pcm, Model::Level), [&pcm[..]]);
        assert_eq!(pieces(&[], Model::Level), [&[0u8; 0][..]]);
    }
}
