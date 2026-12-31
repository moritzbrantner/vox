//! The stuttering-specific detector: transcript and pause events, acoustic events, their fusion,
//! and the report built from them.

mod acoustics;
mod report;
mod statistics;
mod transcript;

use std::collections::HashMap;

use audio_analysis_core::CaptureMetrics;
use thiserror::Error;

pub(crate) use acoustics::AcousticObservations;
pub use report::*;
pub(crate) use statistics::{
    blocker_stats, classify_severity, event_applies_to_segment, segment_average_confidence,
    speech_stats_from_totals,
};
pub(crate) use transcript::{block_event, is_filler, segment_events};
pub use transcript::{timed_tokens, TimedToken};

use crate::capture::measure_analyzed_window;
use acoustics::analyze_acoustics;
use statistics::{chunk_analysis, speech_stats};
use transcript::detect_blocks;

#[derive(Debug, Error)]
pub enum SpeechAnalysisError {
    #[error("{0}")]
    Invalid(String),
    #[error("{0}")]
    Audio(#[from] media_core::DetectError),
}

type Result<T> = std::result::Result<T, SpeechAnalysisError>;

/// Bump whenever the detector's output can change for the same input; saved sessions record it.
pub const SPEECH_ANALYSIS_VERSION: &str = "4";

/// Which candidate detections the analyzer reports as events. A candidate of a listed kind that
/// only the audio supports (`EventSource::Acoustic`: no transcript or captured-pause evidence
/// fused with it) is withheld as insufficient evidence instead.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EvidencePolicy {
    pub withheld_audio_only: &'static [StutterKind],
}

impl EvidencePolicy {
    /// Every candidate that passes its threshold is an event (the detector before #27).
    pub const REPORT_ALL: Self = Self {
        withheld_audio_only: &[],
    };
    /// Audio-only sound repetitions are withheld (first #27 slice): on SEP-28k, repeated onset
    /// bursts fire on fluent speech about as often as on sound repetitions
    /// (`docs/benchmarks/sep28k-sound-repetition.md`). Kept as the block slice's baseline.
    pub const WITHHOLD_SOUND_REPETITIONS: Self = Self {
        withheld_audio_only: &[StutterKind::SoundRepetition],
    };
    /// Audio-only blocks are withheld too (third #27 slice): on SEP-28k no silent-gap rule
    /// separates blocks from thinking pauses, turn-taking gaps or quiet input
    /// (`docs/benchmarks/sep28k-block.md`).
    pub const WITHHOLD_SOUND_REPETITIONS_AND_BLOCKS: Self = Self {
        withheld_audio_only: &[StutterKind::SoundRepetition, StutterKind::Block],
    };

    pub fn withholds(&self, event: &StutterEvent) -> bool {
        event.source == Some(EventSource::Acoustic)
            && self.withheld_audio_only.contains(&event.kind)
    }
}

/// How prolongations are found in the audio.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProlongationRule {
    /// A speech-activity interval of at least 0.45 s with at most one onset or a stable pitch
    /// (the detector before the second #27 slice). Kept as the benchmark baseline.
    SpeechInterval,
    /// A stretch of at least `STATIONARY_MIN_SECONDS` whose short-time spectrum barely changes
    /// from frame to frame (`docs/benchmarks/sep28k-prolongation.md`).
    SpectralStationarity,
}

/// The analyzer configuration: which acoustic rules run and which candidates become events.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Detector {
    pub evidence: EvidencePolicy,
    pub prolongation: ProlongationRule,
}

/// The configuration the product uses; the benchmark compares candidates with it.
pub const PRODUCT_DETECTOR: Detector = Detector {
    evidence: EvidencePolicy::WITHHOLD_SOUND_REPETITIONS_AND_BLOCKS,
    prolongation: ProlongationRule::SpectralStationarity,
};

/// The report alone, as the detector's own tests read it; production and the benchmark use
/// `speech_pipeline::analyze_speech_session`, which adds the cited observations.
#[cfg(test)]
pub fn analyze_speech_session_impl(request: AnalyzeSpeechRequest) -> Result<AnalysisReport> {
    analyze_with_evidence(request, PRODUCT_DETECTOR).map(|(report, _)| report)
}

/// The stuttering-specific detector. Every stage gives its events `evidence` citing the
/// observations they rest on (ids from `speech_pipeline`); fusion merges the evidence of the
/// candidates it combines. Also returns the acoustic observations, when audio was analyzed.
pub(crate) fn analyze_with_evidence(
    request: AnalyzeSpeechRequest,
    detector: Detector,
) -> Result<(AnalysisReport, Option<AcousticObservations>)> {
    let mut events = Vec::new();
    let mut tokens = Vec::new();
    let mut duration = 0.0_f64;
    let mut speaking_duration_seconds = 0.0_f64;

    for (segment_index, segment) in request
        .segments
        .iter()
        .enumerate()
        .filter(|(_, segment)| segment.is_final)
    {
        if !segment.start_seconds.is_finite() || !segment.end_seconds.is_finite() {
            return Err(SpeechAnalysisError::Invalid(
                "segment times must be finite".to_string(),
            ));
        }
        let _segment_quality = (
            segment.confidence.unwrap_or(1.0),
            segment.speaker_score.unwrap_or(1.0),
        );
        duration = duration.max(segment.end_seconds);
        speaking_duration_seconds += (segment.end_seconds - segment.start_seconds).max(0.0);
        let segment_tokens = timed_tokens(segment_index, segment);
        events.extend(segment_events(segment, &segment_tokens));
        tokens.extend(segment_tokens);
    }

    events.extend(detect_blocks(&request.pauses));
    let mut acoustic = analyze_acoustics(&request, detector.prolongation)?;
    let capture = measure_capture(&request)?;
    if let Some(acoustic) = &acoustic {
        duration =
            duration.max(request.audio_start_seconds + acoustic.stats.analyzed_duration_seconds);
    }
    events = fuse_events(
        events,
        acoustic
            .as_ref()
            .map_or(&[][..], |value| value.events.as_slice()),
    );
    events.sort_by(|left, right| left.start_seconds.total_cmp(&right.start_seconds));
    events.dedup_by(|left, right| {
        left.kind == right.kind
            && (left.start_seconds - right.start_seconds).abs() < 0.08
            && left.text == right.text
    });
    // Withholding is a pure partition of the fused events, so `EvidencePolicy::REPORT_ALL` events are exactly
    // the events plus the withheld candidates of the same input.
    let mut insufficient_evidence = Vec::new();
    if !detector.evidence.withheld_audio_only.is_empty() {
        let (withheld, kept): (Vec<_>, Vec<_>) = events
            .into_iter()
            .partition(|event| detector.evidence.withholds(event));
        events = kept;
        insufficient_evidence = withheld
            .into_iter()
            .map(|candidate| PossibleEvent {
                reason: InsufficientEvidenceReason::AudioOnly,
                candidate,
            })
            .collect();
    }

    let word_count = tokens
        .iter()
        .filter(|token| !is_filler(&token.normalized))
        .count();
    let total_duration_seconds = duration.max(
        request
            .pauses
            .iter()
            .map(|pause| pause.end_seconds)
            .fold(0.0, f64::max),
    );
    let minutes = (total_duration_seconds / 60.0).max(1.0 / 60.0);
    let stutters_per_minute = events.len() as f64 / minutes;
    let severity = classify_severity(stutters_per_minute, word_count, events.len());
    let mut by_kind = HashMap::new();
    for event in &events {
        *by_kind.entry(event.kind).or_insert(0) += 1;
    }
    let speech_stats = speech_stats(
        total_duration_seconds,
        speaking_duration_seconds,
        &request.pauses,
        word_count,
        events.len(),
        request
            .segments
            .iter()
            .filter(|segment| segment.is_final)
            .count(),
    );
    let blocker_stats = blocker_stats(&events, total_duration_seconds);
    let chunks = chunk_analysis(&request.segments, &request.pauses, &events);
    let acoustic_observations = acoustic.as_mut().map(|value| AcousticObservations {
        analyzed_seconds: value.stats.analyzed_duration_seconds,
        speech_spans: std::mem::take(&mut value.speech_spans),
        onsets: std::mem::take(&mut value.onsets),
    });

    let report = AnalysisReport {
        analyzer_version: SPEECH_ANALYSIS_VERSION,
        session_started_at: request.session_started_at,
        total_duration_seconds,
        word_count,
        stutter_count: events.len(),
        stutters_per_minute,
        severity,
        speech_stats,
        blocker_stats,
        chunks,
        events,
        by_kind,
        acoustic_stats: acoustic.map(|value| value.stats),
        capture_metrics: capture,
        observations: None,
        capabilities: None,
        insufficient_evidence,
    };
    Ok((report, acoustic_observations))
}

/// Measures the analyzed audio window before clamping, so out-of-range input counts as clipped.
fn measure_capture(request: &AnalyzeSpeechRequest) -> Result<Option<CaptureMetrics>> {
    let (Some(samples), Some(sample_rate)) = (&request.samples, request.sample_rate) else {
        return Ok(None);
    };
    measure_analyzed_window(samples, sample_rate).map(Some)
}

fn fuse_events(
    transcript_events: Vec<StutterEvent>,
    acoustic_events: &[StutterEvent],
) -> Vec<StutterEvent> {
    let mut used_acoustic = vec![false; acoustic_events.len()];
    let mut fused = Vec::new();
    for mut text_event in transcript_events {
        if let Some((index, acoustic)) =
            acoustic_events
                .iter()
                .enumerate()
                .find(|(index, candidate)| {
                    !used_acoustic[*index]
                        && candidate.kind == text_event.kind
                        && overlap_seconds(
                            candidate.start_seconds,
                            candidate.end_seconds,
                            text_event.start_seconds,
                            text_event.end_seconds,
                        ) >= 0.1
                })
        {
            used_acoustic[index] = true;
            text_event.start_seconds = text_event.start_seconds.min(acoustic.start_seconds);
            text_event.end_seconds = text_event.end_seconds.max(acoustic.end_seconds);
            text_event.detail = format!("{}; {}", text_event.detail, acoustic.detail);
            text_event.confidence =
                (text_event.confidence.max(acoustic.confidence) + 0.08).min(0.98);
            text_event.source = Some(EventSource::Fused);
            text_event.acoustic_evidence = acoustic.acoustic_evidence.clone();
            if let (Some(text), Some(acoustic)) = (&mut text_event.evidence, &acoustic.evidence) {
                text.supporting.extend(acoustic.supporting.iter().cloned());
                text.explanation = format!(
                    "{} Fused with the overlapping acoustic candidate {}: {}",
                    text.explanation, acoustic.id, acoustic.explanation
                );
            }
        } else {
            text_event.source = text_event.source.or(Some(EventSource::Transcript));
        }
        fused.push(text_event);
    }
    for (index, acoustic) in acoustic_events.iter().enumerate() {
        if !used_acoustic[index] && passes_acoustic_threshold(acoustic) {
            fused.push(acoustic.clone());
        }
    }
    fused
}

fn passes_acoustic_threshold(event: &StutterEvent) -> bool {
    match event.kind {
        StutterKind::SoundRepetition => event.confidence >= 0.68,
        StutterKind::Block | StutterKind::Prolongation => event.confidence >= 0.60,
        _ => event.confidence >= 0.55,
    }
}

fn overlaps(left_start: f64, left_end: f64, right_start: f64, right_end: f64) -> bool {
    left_start < right_end && right_start < left_end
}

pub(crate) fn overlap_seconds(
    left_start: f64,
    left_end: f64,
    right_start: f64,
    right_end: f64,
) -> f64 {
    (left_end.min(right_end) - left_start.max(right_start)).max(0.0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::capture::{capture_metrics_impl, CaptureMetricsRequest, ANALYZED_AUDIO_SECONDS};
    use crate::speech_reference::sine;

    #[test]
    fn detects_word_repetition_and_prolongation() {
        let report = analyze_speech_session_impl(AnalyzeSpeechRequest {
            segments: vec![TranscriptSegmentInput {
                text: "I I want to sssstart now".to_string(),
                start_seconds: 0.0,
                end_seconds: 3.0,
                confidence: None,
                speaker_score: None,
                is_final: true,
                alignment: None,
            }],
            pauses: Vec::new(),
            session_started_at: None,
            samples: None,
            sample_rate: None,
            audio_start_seconds: 0.0,
        })
        .unwrap();

        assert_eq!(report.word_count, 6);
        assert!(report
            .events
            .iter()
            .any(|event| event.kind == StutterKind::WordRepetition));
        assert!(report
            .events
            .iter()
            .any(|event| event.kind == StutterKind::Prolongation));
        assert_eq!(report.chunks.len(), 1);
        assert_eq!(report.chunks[0].word_count, 6);
        assert!(report.speech_stats.words_per_minute > 0.0);
    }

    #[test]
    fn unaligned_segments_get_no_prolongation_timing() {
        let report = analyze_speech_session_impl(AnalyzeSpeechRequest {
            segments: vec![TranscriptSegmentInput {
                text: "I I want to sssstart now".to_string(),
                start_seconds: 0.0,
                end_seconds: 3.0,
                confidence: None,
                speaker_score: None,
                is_final: true,
                alignment: Some(SegmentAlignment::Unaligned),
            }],
            pauses: Vec::new(),
            session_started_at: None,
            samples: None,
            sample_rate: None,
            audio_start_seconds: 0.0,
        })
        .unwrap();

        assert!(report
            .events
            .iter()
            .any(|event| event.kind == StutterKind::WordRepetition));
        assert!(!report
            .events
            .iter()
            .any(|event| event.kind == StutterKind::Prolongation));
    }

    #[test]
    fn detects_blocks_from_pauses() {
        let report = analyze_speech_session_impl(AnalyzeSpeechRequest {
            segments: Vec::new(),
            pauses: vec![PauseInput {
                start_seconds: 1.0,
                end_seconds: 2.0,
                after_text: Some("then".to_string()),
            }],
            session_started_at: None,
            samples: None,
            sample_rate: None,
            audio_start_seconds: 0.0,
        })
        .unwrap();

        assert_eq!(report.stutter_count, 1);
        assert_eq!(report.events[0].kind, StutterKind::Block);
        assert_eq!(report.blocker_stats.block_count, 1);
        assert_eq!(report.blocker_stats.total_block_seconds, 1.0);
        assert_eq!(report.blocker_stats.longest_block_seconds, 1.0);
    }

    fn silent_gap_request(pauses: Vec<PauseInput>) -> AnalyzeSpeechRequest {
        let sample_rate = 16_000;
        let samples = joined(vec![
            sine(220.0, sample_rate, 0.6),
            vec![0.0; (sample_rate as f32 * 0.8) as usize],
            sine(220.0, sample_rate, 0.6),
        ]);
        AnalyzeSpeechRequest {
            segments: vec![TranscriptSegmentInput {
                text: "then".to_string(),
                start_seconds: 1.4,
                end_seconds: 2.0,
                confidence: None,
                speaker_score: None,
                is_final: true,
                alignment: None,
            }],
            pauses,
            session_started_at: None,
            samples: Some(samples),
            sample_rate: Some(sample_rate),
            audio_start_seconds: 0.0,
        }
    }

    fn audio_only_block(event: &StutterEvent) -> bool {
        event.kind == StutterKind::Block && event.source == Some(EventSource::Acoustic)
    }

    #[test]
    fn detects_silent_block_from_audio() {
        let (report, _) =
            analyze_with_evidence(silent_gap_request(Vec::new()), REPORT_ALL).unwrap();
        assert!(report.acoustic_stats.is_some());
        assert!(report.events.iter().any(audio_only_block));
    }

    #[test]
    fn audio_only_blocks_are_withheld_and_left_out_of_block_stats() {
        let report = analyze_speech_session_impl(silent_gap_request(Vec::new())).unwrap();

        assert!(!report
            .events
            .iter()
            .any(|event| event.kind == StutterKind::Block));
        assert_eq!(report.blocker_stats.block_count, 0);
        assert_eq!(report.stutter_count, report.events.len());
        let possible = report
            .insufficient_evidence
            .iter()
            .find(|possible| audio_only_block(&possible.candidate))
            .expect("the silent gap is kept as a possible block");
        assert_eq!(possible.reason, InsufficientEvidenceReason::AudioOnly);
        let evidence = possible.candidate.evidence.as_ref().unwrap();
        assert!(evidence.explanation.contains("thinking pause"));
        assert!(!evidence.supporting.is_empty());
    }

    #[test]
    fn a_silent_gap_with_a_captured_pause_stays_a_block() {
        // A captured pause is evidence beyond the audio: the acoustic gap fuses with the pause
        // block and is reported.
        let report = analyze_speech_session_impl(silent_gap_request(vec![PauseInput {
            start_seconds: 0.6,
            end_seconds: 1.4,
            after_text: None,
        }]))
        .unwrap();

        assert!(report.events.iter().any(|event| {
            event.kind == StutterKind::Block && event.source == Some(EventSource::Fused)
        }));
        assert!(!report
            .insufficient_evidence
            .iter()
            .any(|possible| possible.candidate.kind == StutterKind::Block));
        assert_eq!(report.blocker_stats.block_count, 1);
    }

    #[test]
    fn standalone_capture_metrics_match_the_analysis_report() {
        let sample_rate = 16_000;
        let mut samples = joined(vec![
            sine(220.0, sample_rate, 1.0),
            vec![0.0; sample_rate as usize],
        ]);
        samples[100] = 1.5;
        let report = analyze_speech_session_impl(AnalyzeSpeechRequest {
            segments: Vec::new(),
            pauses: Vec::new(),
            session_started_at: None,
            samples: Some(samples.clone()),
            sample_rate: Some(sample_rate),
            audio_start_seconds: 0.0,
        })
        .unwrap();
        let standalone = capture_metrics_impl(CaptureMetricsRequest {
            samples,
            sample_rate,
        })
        .unwrap();
        assert_eq!(
            serde_json::to_value(standalone).unwrap(),
            serde_json::to_value(report.capture_metrics.unwrap()).unwrap()
        );
        assert!(capture_metrics_impl(CaptureMetricsRequest {
            samples: vec![0.0; 10],
            sample_rate: 0,
        })
        .is_err());
    }

    #[test]
    fn reports_capture_metrics_of_the_unclamped_analyzed_window() {
        let sample_rate = 16_000;
        let mut samples = joined(vec![
            sine(220.0, sample_rate, 1.0),
            vec![0.0; sample_rate as usize],
        ]);
        samples[100] = 1.5;
        let without_audio = analyze_speech_session_impl(AnalyzeSpeechRequest {
            segments: Vec::new(),
            pauses: Vec::new(),
            session_started_at: None,
            samples: None,
            sample_rate: None,
            audio_start_seconds: 0.0,
        })
        .unwrap();
        assert!(without_audio.capture_metrics.is_none());

        let report = analyze_speech_session_impl(AnalyzeSpeechRequest {
            segments: Vec::new(),
            pauses: Vec::new(),
            session_started_at: None,
            samples: Some(samples),
            sample_rate: Some(sample_rate),
            audio_start_seconds: 0.0,
        })
        .unwrap();
        let metrics = report.capture_metrics.expect("capture metrics");
        assert_eq!(metrics.sample_rate, sample_rate);
        assert_eq!(metrics.channels, 1);
        assert!((metrics.duration_seconds - 2.0).abs() < 1e-9);
        assert_eq!(metrics.clipped_sample_count, 1);
        assert!((metrics.no_input_seconds - 1.0).abs() < 0.021);
        assert!((metrics.activity_seconds - 1.0).abs() < 0.021);

        let short = analyze_speech_session_impl(AnalyzeSpeechRequest {
            segments: Vec::new(),
            pauses: Vec::new(),
            session_started_at: None,
            samples: Some(vec![0.1; 800]),
            sample_rate: Some(sample_rate),
            audio_start_seconds: 0.0,
        })
        .unwrap();
        assert!(short.acoustic_stats.is_none());
        let metrics = short.capture_metrics.expect("short capture metrics");
        assert!((metrics.duration_seconds - 0.05).abs() < 1e-9);

        let long = vec![0.0; sample_rate as usize * (ANALYZED_AUDIO_SECONDS + 5)];
        let report = analyze_speech_session_impl(AnalyzeSpeechRequest {
            segments: Vec::new(),
            pauses: Vec::new(),
            session_started_at: None,
            samples: Some(long),
            sample_rate: Some(sample_rate),
            audio_start_seconds: 0.0,
        })
        .unwrap();
        let metrics = report.capture_metrics.expect("capture metrics");
        assert!((metrics.duration_seconds - ANALYZED_AUDIO_SECONDS as f64).abs() < 1e-9);
    }

    #[test]
    fn detects_audio_prolongation() {
        let sample_rate = 16_000;
        let samples = sine(180.0, sample_rate, 0.9);

        let report = analyze_speech_session_impl(AnalyzeSpeechRequest {
            segments: vec![TranscriptSegmentInput {
                text: "start".to_string(),
                start_seconds: 0.0,
                end_seconds: 0.9,
                confidence: None,
                speaker_score: None,
                is_final: true,
                alignment: None,
            }],
            pauses: Vec::new(),
            session_started_at: None,
            samples: Some(samples),
            sample_rate: Some(sample_rate),
            audio_start_seconds: 0.0,
        })
        .unwrap();

        assert!(report.events.iter().any(|event| {
            event.kind == StutterKind::Prolongation && event.source == Some(EventSource::Acoustic)
        }));
    }

    fn audio_only(samples: Vec<f32>) -> AnalyzeSpeechRequest {
        AnalyzeSpeechRequest {
            segments: Vec::new(),
            pauses: Vec::new(),
            session_started_at: None,
            samples: Some(samples),
            sample_rate: Some(16_000),
            audio_start_seconds: 0.0,
        }
    }

    fn acoustic_prolongations(request: AnalyzeSpeechRequest) -> Vec<StutterEvent> {
        analyze_speech_session_impl(request)
            .unwrap()
            .events
            .into_iter()
            .filter(|event| event.kind == StutterKind::Prolongation)
            .collect()
    }

    #[test]
    fn sustained_sound_is_one_prolongation_timed_to_the_sound() {
        let mut samples = vec![0.0; 8_000];
        samples.extend(sine(180.0, 16_000, 0.8));
        samples.extend(vec![0.0; 8_000]);
        let events = acoustic_prolongations(audio_only(samples));
        assert_eq!(events.len(), 1);
        let event = &events[0];
        assert_eq!(event.source, Some(EventSource::Acoustic));
        assert!((event.start_seconds - 0.5).abs() < 0.05, "{event:?}");
        assert!((event.end_seconds - 1.3).abs() < 0.05, "{event:?}");
        let evidence = event.evidence.as_ref().unwrap();
        assert!(evidence.supporting[0].starts_with("acoustic:speech:"));
        assert!(evidence.explanation.contains("cannot tell"));
    }

    #[test]
    fn changing_sounds_are_not_a_prolongation() {
        // Continuous voicing whose spectrum changes every 120 ms, like ordinary speech.
        let mut samples = Vec::new();
        for frequency in [
            180.0, 700.0, 300.0, 1_400.0, 220.0, 900.0, 450.0, 2_000.0, 260.0, 1_100.0,
        ] {
            samples.extend(sine(frequency, 16_000, 0.12));
        }
        assert!(acoustic_prolongations(audio_only(samples)).is_empty());
    }

    #[test]
    fn short_sustained_sound_and_silence_are_not_prolongations() {
        let mut samples = vec![0.0; 8_000];
        samples.extend(sine(180.0, 16_000, 0.3));
        samples.extend(vec![0.0; 8_000]);
        assert!(acoustic_prolongations(audio_only(samples)).is_empty());
        assert!(acoustic_prolongations(audio_only(vec![0.0; 32_000])).is_empty());
    }

    /// Two 1 s tones with a 0.8 s silence between them.
    fn two_tones() -> Vec<f32> {
        let mut samples = sine(180.0, 16_000, 1.0);
        samples.extend(vec![0.0; 12_800]);
        samples.extend(sine(180.0, 16_000, 1.0));
        samples
    }

    /// `two_tones` as the audio of the end of a session: it starts `audio_start_seconds` in.
    fn late_audio(audio_start_seconds: f64) -> AnalyzeSpeechRequest {
        AnalyzeSpeechRequest {
            audio_start_seconds,
            ..audio_only(two_tones())
        }
    }

    #[test]
    fn times_acoustic_events_on_the_session_clock() {
        use crate::speech_reference::segment;

        // The words at the session time of the sound label it, not the words 210 s earlier.
        let start = 210.0;
        let report = analyze_speech_session_impl(AnalyzeSpeechRequest {
            segments: vec![
                segment("opening words", 0.0, 0.9, true),
                segment("before", start, start + 1.0, true),
                segment("after", start + 1.8, start + 2.8, true),
            ],
            ..late_audio(start)
        })
        .unwrap();
        let held = report
            .events
            .iter()
            .filter(|event| {
                event.kind == StutterKind::Prolongation
                    && event.source == Some(EventSource::Acoustic)
            })
            .collect::<Vec<_>>();
        assert_eq!(
            held.iter()
                .map(|event| event.text.as_str())
                .collect::<Vec<_>>(),
            ["before", "after"]
        );
        assert!((held[0].start_seconds - 210.0).abs() < 0.05, "{held:?}");
        assert!((held[1].start_seconds - 211.8).abs() < 0.05, "{held:?}");
        assert!((held[1].end_seconds - 212.8).abs() < 0.05, "{held:?}");

        // The same audio at 0 and at 210 s gives the same candidates, 210 s apart.
        let candidates = |audio_start_seconds: f64| {
            let (report, observations) =
                analyze_with_evidence(late_audio(audio_start_seconds), REPORT_ALL).unwrap();
            (report, observations.unwrap())
        };
        let (early, early_observations) = candidates(0.0);
        let (late, late_observations) = candidates(start);
        let shifted = |early: f64, late: f64| (late - early - start).abs() < 1e-9;
        assert!(early
            .events
            .iter()
            .any(|event| event.kind == StutterKind::Block));
        assert_eq!(early.events.len(), late.events.len());
        for (early, late) in early.events.iter().zip(&late.events) {
            assert_eq!((early.kind, &early.text), (late.kind, &late.text));
            assert!(
                shifted(early.start_seconds, late.start_seconds)
                    && shifted(early.end_seconds, late.end_seconds),
                "{early:?} {late:?}"
            );
        }
        assert_eq!(
            early_observations.speech_spans.len(),
            late_observations.speech_spans.len()
        );
        for (early, late) in early_observations
            .speech_spans
            .iter()
            .zip(&late_observations.speech_spans)
        {
            assert!(
                shifted(early.start_seconds, late.start_seconds)
                    && shifted(early.end_seconds, late.end_seconds),
                "{early:?} {late:?}"
            );
        }
        assert_eq!(
            early_observations.onsets.len(),
            late_observations.onsets.len()
        );
        for (early, late) in early_observations
            .onsets
            .iter()
            .zip(&late_observations.onsets)
        {
            assert!(shifted(early.seconds, late.seconds), "{early:?} {late:?}");
        }

        // The time before the analyzed audio counts in the session duration; the audio does not
        // get longer.
        assert!((early.total_duration_seconds - 2.8).abs() < 1e-9);
        assert!((late.total_duration_seconds - 212.8).abs() < 1e-9);
        assert_eq!(
            early.acoustic_stats.unwrap().analyzed_duration_seconds,
            late.acoustic_stats.unwrap().analyzed_duration_seconds
        );
    }

    #[test]
    fn audio_start_seconds_is_optional_and_must_not_be_negative() {
        let request = |start: Option<f64>| {
            let mut body = serde_json::json!({
                "segments": [],
                "pauses": [],
                "samples": two_tones(),
                "sampleRate": 16_000,
            });
            if let Some(start) = start {
                body["audioStartSeconds"] = start.into();
            }
            serde_json::from_value::<AnalyzeSpeechRequest>(body).unwrap()
        };
        assert_eq!(request(None).audio_start_seconds, 0.0);
        assert_eq!(request(Some(210.0)).audio_start_seconds, 210.0);

        for start in [-1.0, f64::NAN, f64::INFINITY] {
            let error = analyze_speech_session_impl(late_audio(start)).unwrap_err();
            assert_eq!(
                error.to_string(),
                "audioStartSeconds must be a non-negative number"
            );
        }
        // As on the compute server, the field is only read together with audio.
        analyze_speech_session_impl(AnalyzeSpeechRequest {
            samples: None,
            sample_rate: None,
            ..late_audio(-1.0)
        })
        .unwrap();
    }

    #[test]
    fn speech_interval_rule_remains_the_benchmark_baseline() {
        // The pre-#27 rule flags a long changing stretch that the product rule leaves alone.
        let mut samples = Vec::new();
        for frequency in [
            180.0, 700.0, 300.0, 1_400.0, 220.0, 900.0, 450.0, 2_000.0, 260.0, 1_100.0,
        ] {
            samples.extend(sine(frequency, 16_000, 0.12));
        }
        let legacy = Detector {
            prolongation: ProlongationRule::SpeechInterval,
            ..PRODUCT_DETECTOR
        };
        let (report, _) = analyze_with_evidence(audio_only(samples), legacy).unwrap();
        assert!(report
            .events
            .iter()
            .any(|event| event.kind == StutterKind::Prolongation));
    }

    fn repeated_bursts_request() -> AnalyzeSpeechRequest {
        let sample_rate = 16_000;
        let mut samples = Vec::new();
        for _ in 0..3 {
            samples.extend(sine(440.0, sample_rate, 0.08));
            samples.extend(vec![0.0; (sample_rate as f32 * 0.12) as usize]);
        }
        AnalyzeSpeechRequest {
            segments: vec![TranscriptSegmentInput {
                text: "start".to_string(),
                start_seconds: 0.0,
                end_seconds: 0.6,
                confidence: None,
                speaker_score: None,
                is_final: true,
                alignment: None,
            }],
            pauses: Vec::new(),
            session_started_at: None,
            samples: Some(samples),
            sample_rate: Some(sample_rate),
            audio_start_seconds: 0.0,
        }
    }

    const REPORT_ALL: Detector = Detector {
        evidence: EvidencePolicy::REPORT_ALL,
        ..PRODUCT_DETECTOR
    };

    fn audio_only_sound_repetition(event: &StutterEvent) -> bool {
        event.kind == StutterKind::SoundRepetition && event.source == Some(EventSource::Acoustic)
    }

    #[test]
    fn detects_repeated_acoustic_bursts() {
        let (report, _) = analyze_with_evidence(repeated_bursts_request(), REPORT_ALL).unwrap();
        assert!(report.events.iter().any(audio_only_sound_repetition));
    }

    #[test]
    fn audio_only_sound_repetitions_are_withheld_and_left_out_of_counts() {
        let (all, _) = analyze_with_evidence(repeated_bursts_request(), REPORT_ALL).unwrap();
        let report = analyze_speech_session_impl(repeated_bursts_request()).unwrap();

        assert!(!report.events.iter().any(audio_only_sound_repetition));
        assert!(!report.insufficient_evidence.is_empty());
        for possible in &report.insufficient_evidence {
            assert_eq!(possible.reason, InsufficientEvidenceReason::AudioOnly);
            assert!(audio_only_sound_repetition(&possible.candidate));
            assert!(possible.candidate.evidence.is_some());
        }
        // Withholding only partitions the events; counts cover the reported ones alone.
        let key = |event: &StutterEvent| (event.kind, event.start_seconds.to_bits());
        let mut partitioned = report
            .events
            .iter()
            .chain(
                report
                    .insufficient_evidence
                    .iter()
                    .map(|possible| &possible.candidate),
            )
            .map(key)
            .collect::<Vec<_>>();
        let mut reported_all = all.events.iter().map(key).collect::<Vec<_>>();
        partitioned.sort_by_key(|(kind, start)| (*start, format!("{kind:?}")));
        reported_all.sort_by_key(|(kind, start)| (*start, format!("{kind:?}")));
        assert_eq!(partitioned, reported_all);
        assert_eq!(report.stutter_count, report.events.len());
        assert!(report.stutter_count < all.stutter_count);
        assert_eq!(report.by_kind.get(&StutterKind::SoundRepetition), None);
    }

    #[test]
    fn fuses_transcript_and_acoustic_prolongation() {
        let sample_rate = 16_000;
        let samples = sine(180.0, sample_rate, 0.9);

        let report = analyze_speech_session_impl(AnalyzeSpeechRequest {
            segments: vec![TranscriptSegmentInput {
                text: "ssssstart".to_string(),
                start_seconds: 0.0,
                end_seconds: 0.9,
                confidence: None,
                speaker_score: None,
                is_final: true,
                alignment: None,
            }],
            pauses: Vec::new(),
            session_started_at: None,
            samples: Some(samples),
            sample_rate: Some(sample_rate),
            audio_start_seconds: 0.0,
        })
        .unwrap();

        let prolongations = report
            .events
            .iter()
            .filter(|event| event.kind == StutterKind::Prolongation)
            .collect::<Vec<_>>();
        assert_eq!(prolongations.len(), 1);
        assert_eq!(prolongations[0].source, Some(EventSource::Fused));
        assert!(prolongations[0].acoustic_evidence.is_some());
    }

    #[test]
    fn rejects_invalid_analysis_audio() {
        let error = analyze_speech_session_impl(AnalyzeSpeechRequest {
            segments: Vec::new(),
            pauses: Vec::new(),
            session_started_at: None,
            samples: Some(vec![0.0, f32::NAN]),
            sample_rate: Some(0),
            audio_start_seconds: 0.0,
        })
        .unwrap_err();

        assert!(error.to_string().contains("sampleRate"));
    }

    fn joined(chunks: Vec<Vec<f32>>) -> Vec<f32> {
        chunks.into_iter().flatten().collect()
    }
}
