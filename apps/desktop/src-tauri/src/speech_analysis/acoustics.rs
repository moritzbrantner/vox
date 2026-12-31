//! The audio part of the analysis: frames, speech activity and onsets from audio-analysis, and the
//! detectors that read them.

use std::collections::HashSet;

use audio_analysis_core::{rms, FrameSpec};
use audio_analysis_fourier::FourierTransform;
use audio_analysis_pitch::{AutocorrelationPitchDetector, PitchDetectorConfig};
use audio_analysis_rhythm::{detect_onsets, onset_envelope, Onset, OnsetDetectorConfig};
use audio_analysis_speakers::{
    EnergyVoiceActivityDetector, SpeakerAudio, VadOptions, VoiceActivityDetector,
};

use crate::capture::ANALYZED_AUDIO_SECONDS;
use crate::speech_pipeline::{onset_id, pause_id, speech_id, AUDIO_OBSERVATION_ID};

use super::report::{
    AcousticEvidence, AcousticStats, AnalyzeSpeechRequest, EventEvidence, EventSource,
    StutterEvent, StutterKind, TranscriptSegmentInput,
};
use super::transcript::{longest_character_run, normalize_token};
use super::{overlap_seconds, overlaps, ProlongationRule, Result, SpeechAnalysisError};

#[derive(Debug, Clone)]
struct AcousticFrame {
    start_seconds: f64,
    end_seconds: f64,
    /// log10 power in `SPECTRAL_BANDS` log-spaced bands from 100 Hz to 8 kHz.
    band_log_power: [f64; SPECTRAL_BANDS],
    rms: f64,
    zero_crossing_rate: f64,
    pitch_hz: Option<f64>,
    spectral_centroid_hz: f64,
}

#[derive(Debug, Clone)]
pub(super) struct AcousticAnalysis {
    pub(super) stats: AcousticStats,
    pub(super) events: Vec<StutterEvent>,
    pub(super) speech_spans: Vec<AcousticSpan>,
    pub(super) onsets: Vec<AcousticOnset>,
}

/// Generic speech-activity interval (energy VAD from audio-analysis) in the analyzed window. It
/// says that someone spoke, not who: identity is never inferred from it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct AcousticSpan {
    pub(crate) start_seconds: f64,
    pub(crate) end_seconds: f64,
    pub(crate) score: f32,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct AcousticOnset {
    pub(crate) seconds: f64,
    pub(crate) strength: f32,
}

/// What the acoustic front end observed, for the typed observations of a report.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct AcousticObservations {
    /// Seconds of audio the acoustic analysis read, from the first sample.
    pub(crate) analyzed_seconds: f64,
    pub(crate) speech_spans: Vec<AcousticSpan>,
    pub(crate) onsets: Vec<AcousticOnset>,
}

pub(super) fn analyze_acoustics(
    request: &AnalyzeSpeechRequest,
    prolongation_rule: ProlongationRule,
) -> Result<Option<AcousticAnalysis>> {
    let (samples, sample_rate) = match (&request.samples, request.sample_rate) {
        (None, None) => return Ok(None),
        (Some(samples), Some(sample_rate)) => (samples.as_slice(), sample_rate),
        _ => {
            return Err(SpeechAnalysisError::Invalid(
                "samples and sampleRate must be provided together".to_string(),
            ))
        }
    };
    // Every time below is on the session clock, like the segments and pauses it is compared with.
    let audio_start_seconds = request.audio_start_seconds;
    if !audio_start_seconds.is_finite() || audio_start_seconds < 0.0 {
        return Err(SpeechAnalysisError::Invalid(
            "audioStartSeconds must be a non-negative number".to_string(),
        ));
    }
    if !validate_analysis_audio(samples, sample_rate)? {
        // Too short for acoustic analysis; the report still carries its capture metrics, so the
        // quality gate can call it too short instead of the run falling back without them.
        return Ok(None);
    }

    let target_sample_rate = 16_000_u32;
    let mut normalized = samples
        .iter()
        .map(|sample| sample.clamp(-1.0, 1.0))
        .collect::<Vec<_>>();
    if sample_rate != target_sample_rate {
        normalized = resample_linear(&normalized, sample_rate, target_sample_rate);
    }
    normalized.truncate(target_sample_rate as usize * ANALYZED_AUDIO_SECONDS);
    if normalized.is_empty() {
        return Ok(None);
    }

    let frame_size = (target_sample_rate as f64 * 0.03).round() as usize;
    let hop_size = (target_sample_rate as f64 * 0.01).round() as usize;
    let frames = acoustic_frames(
        &normalized,
        target_sample_rate,
        frame_size,
        hop_size,
        audio_start_seconds,
    )?;
    if frames.is_empty() {
        return Ok(None);
    }

    let rms_values = frames.iter().map(|frame| frame.rms).collect::<Vec<_>>();
    let noise_floor_rms = percentile(&rms_values, 0.2);
    let mean_rms_value = mean(&rms_values);
    let speech_threshold = (noise_floor_rms * 3.0)
        .max(0.01)
        .min((mean_rms_value * 0.8).max(0.01));
    let silence_threshold = (noise_floor_rms * 1.5).max(0.006);

    let audio = SpeakerAudio::mono(&normalized, target_sample_rate)?;
    let mut speech_spans = EnergyVoiceActivityDetector
        .detect_speech(
            &audio,
            &VadOptions {
                rms_threshold: speech_threshold as f32,
                frame_seconds: 0.03,
                hop_seconds: 0.01,
                min_speech_seconds: 0.08,
                merge_gap_seconds: 0.08,
                ..VadOptions::unpadded()
            },
        )?
        .segments;
    for span in &mut speech_spans {
        span.start_seconds += audio_start_seconds;
        span.end_seconds += audio_start_seconds;
    }

    let frame_spec = FrameSpec::new(frame_size, hop_size)?;
    let envelope = onset_envelope(&normalized, target_sample_rate, frame_spec)?;
    let strengths = envelope
        .iter()
        .map(|item| item.strength as f64)
        .collect::<Vec<_>>();
    let onset_threshold = (median(&strengths) + 1.5 * mad(&strengths)).max(0.03) as f32;
    let mut onsets = detect_onsets(
        &envelope,
        OnsetDetectorConfig {
            strength_threshold: onset_threshold,
            min_interval_seconds: 0.07,
        },
    )?;
    for onset in &mut onsets {
        onset.timestamp_seconds += audio_start_seconds;
    }

    let mut events = Vec::new();
    events.extend(detect_acoustic_blocks(
        &frames,
        &speech_spans,
        &onsets,
        request,
        silence_threshold,
    ));
    events.extend(match prolongation_rule {
        ProlongationRule::SpeechInterval => {
            detect_acoustic_prolongations(&frames, &speech_spans, &onsets, request)
        }
        ProlongationRule::SpectralStationarity => detect_stationary_prolongations(
            &frames,
            &speech_spans,
            &onsets,
            request,
            speech_threshold * STATIONARY_ENERGY_FRACTION,
        ),
    });
    events.extend(detect_acoustic_repetitions(&frames, &onsets, request));

    let analyzed_duration_seconds = normalized.len() as f64 / target_sample_rate as f64;
    let speech_duration_seconds = speech_spans
        .iter()
        .map(|span| span.duration_seconds().max(0.0))
        .sum::<f64>();
    let stats = AcousticStats {
        analyzed_duration_seconds,
        speech_duration_seconds,
        silence_duration_seconds: (analyzed_duration_seconds - speech_duration_seconds).max(0.0),
        voice_activity_ratio: if analyzed_duration_seconds <= 0.0 {
            0.0
        } else {
            speech_duration_seconds / analyzed_duration_seconds
        },
        onset_count: onsets.len(),
        mean_onset_rate: if analyzed_duration_seconds <= 0.0 {
            0.0
        } else {
            onsets.len() as f64 / analyzed_duration_seconds
        },
        mean_rms: mean_rms_value,
        noise_floor_rms,
    };

    Ok(Some(AcousticAnalysis {
        stats,
        events,
        speech_spans: speech_spans
            .iter()
            .map(|span| AcousticSpan {
                start_seconds: span.start_seconds,
                end_seconds: span.end_seconds,
                score: span.score,
            })
            .collect(),
        onsets: onsets
            .iter()
            .map(|onset| AcousticOnset {
                seconds: onset.timestamp_seconds,
                strength: onset.strength,
            })
            .collect(),
    }))
}

/// Rejects malformed audio; returns whether it is long enough (250 ms) for acoustic analysis.
fn validate_analysis_audio(samples: &[f32], sample_rate: u32) -> Result<bool> {
    if sample_rate == 0 {
        return Err(SpeechAnalysisError::Invalid(
            "sampleRate must be greater than zero".to_string(),
        ));
    }
    if samples.iter().any(|sample| !sample.is_finite()) {
        return Err(SpeechAnalysisError::Invalid(
            "audio samples must be finite".to_string(),
        ));
    }
    Ok(samples.len() >= (sample_rate as usize / 4).max(1024))
}

fn acoustic_frames(
    samples: &[f32],
    sample_rate: u32,
    frame_size: usize,
    hop_size: usize,
    audio_start_seconds: f64,
) -> Result<Vec<AcousticFrame>> {
    let frame_spec = FrameSpec::new(frame_size, hop_size)?;
    let pitch_detector = AutocorrelationPitchDetector::new(PitchDetectorConfig {
        min_frequency_hz: 50.0,
        max_frequency_hz: 2_000.0,
        confidence_threshold: 0.45,
    })?;
    let fourier = FourierTransform::new(512)?;
    let mut frames = Vec::new();
    for (start_sample, frame) in frame_spec.frames(samples) {
        let rms_value = rms(frame) as f64;
        let pitch = pitch_detector
            .estimate_samples(frame, sample_rate)?
            .frequency_hz
            .map(|value| value as f64);
        let spectrum = fourier.analyze_samples(frame, sample_rate)?;
        let spectral = spectrum.features();
        frames.push(AcousticFrame {
            band_log_power: band_log_power(&spectrum),
            start_seconds: audio_start_seconds + start_sample as f64 / sample_rate as f64,
            end_seconds: audio_start_seconds
                + (start_sample + frame.len()).min(samples.len()) as f64 / sample_rate as f64,
            rms: rms_value,
            zero_crossing_rate: zero_crossing_rate(frame),
            pitch_hz: pitch,
            spectral_centroid_hz: spectral.centroid_hz as f64,
        });
    }
    Ok(frames)
}

fn detect_acoustic_blocks(
    frames: &[AcousticFrame],
    speech_spans: &[audio_analysis_speakers::SpeechSpan],
    onsets: &[Onset],
    request: &AnalyzeSpeechRequest,
    silence_threshold: f64,
) -> Vec<StutterEvent> {
    let mut events = Vec::new();
    for (span_index, pair) in speech_spans.windows(2).enumerate() {
        let left = pair[0];
        let right = pair[1];
        let duration = right.start_seconds - left.end_seconds;
        if !(0.5..=1.25).contains(&duration) {
            continue;
        }
        let gap_frames = frames
            .iter()
            .filter(|frame| {
                frame.start_seconds >= left.end_seconds && frame.end_seconds <= right.start_seconds
            })
            .collect::<Vec<_>>();
        if gap_frames.iter().any(|frame| frame.rms > silence_threshold) {
            continue;
        }
        let overlapping_pauses = request
            .pauses
            .iter()
            .enumerate()
            .filter(|(_, pause)| {
                overlap_seconds(
                    pause.start_seconds,
                    pause.end_seconds,
                    left.end_seconds,
                    right.start_seconds,
                ) >= 0.1
            })
            .map(|(index, _)| pause_id(index))
            .collect::<Vec<_>>();
        let has_pause = !overlapping_pauses.is_empty();
        let following_onsets = onsets
            .iter()
            .enumerate()
            .filter(|(_, onset)| {
                onset.timestamp_seconds >= right.start_seconds
                    && onset.timestamp_seconds <= right.start_seconds + 0.18
            })
            .map(|(index, _)| onset_id(index))
            .collect::<Vec<_>>();
        let followed_by_onset = !following_onsets.is_empty();
        let mut supporting = vec![speech_id(span_index), speech_id(span_index + 1)];
        supporting.extend(following_onsets);
        supporting.extend(overlapping_pauses);
        let confidence = (0.62_f64
            + if followed_by_onset { 0.1 } else { 0.0 }
            + if has_pause { 0.1 } else { 0.0 })
        .min(0.95_f64) as f32;
        events.push(StutterEvent {
            kind: StutterKind::Block,
            start_seconds: left.end_seconds,
            end_seconds: right.start_seconds,
            text: nearest_text_after(&request.segments, right.start_seconds)
                .unwrap_or_else(|| "pause".to_string()),
            detail: format!("{duration:.1}s acoustic silent block before speech"),
            confidence,
            source: Some(EventSource::Acoustic),
            acoustic_evidence: Some(AcousticEvidence {
                silence_seconds: Some(duration),
                onset_count: Some(if followed_by_onset { 1 } else { 0 }),
                energy_rms: Some(mean_refs(&gap_frames, |frame| frame.rms)),
                zero_crossing_rate: Some(mean_refs(&gap_frames, |frame| frame.zero_crossing_rate)),
                ..AcousticEvidence::default()
            }),
            evidence: Some(EventEvidence::new(
                format!("block:{}", speech_id(span_index)),
                supporting,
                format!(
                    "{duration:.2} s without speech activity or energy above the silence threshold between two speech-activity intervals{}{}. Audio alone cannot tell a block from a thinking pause, a turn-taking gap or quiet input.",
                    if followed_by_onset { "; speech resumes with an onset" } else { "" },
                    if has_pause { "; a captured pause overlaps the gap" } else { "" },
                ),
            )),
        });
    }
    events
}

const SPECTRAL_BANDS: usize = 16;

/// A prolongation needs at least this long a spectrally stationary stretch. Ordinary speech
/// changes sound every 0.1–0.3 s. Chosen on the SEP-28k training partition (F1 plateau
/// 0.42–0.46 s; `docs/benchmarks/sep28k-prolongation.md`).
const STATIONARY_MIN_SECONDS: f64 = 0.45;

/// Largest frame-to-frame change of the band log-power vector (Euclidean, log10 units: 2.0 is
/// 20 dB spread over 16 bands) that still counts as the same sound.
const STATIONARY_MAX_CHANGE: f64 = 2.0;

/// A stationary frame must carry at least this fraction of the speech-activity threshold, so a
/// steady silence or noise floor is not a sustained sound.
const STATIONARY_ENERGY_FRACTION: f64 = 0.5;

fn band_log_power(spectrum: &audio_analysis_core::spectral::Spectrum) -> [f64; SPECTRAL_BANDS] {
    let mut power = [0.0_f64; SPECTRAL_BANDS];
    let octaves = (8_000.0_f64 / 100.0).ln();
    for bin in &spectrum.bins {
        let frequency = bin.frequency_hz as f64;
        if !(100.0..8_000.0).contains(&frequency) {
            continue;
        }
        let band = ((frequency / 100.0).ln() / octaves * SPECTRAL_BANDS as f64) as usize;
        power[band.min(SPECTRAL_BANDS - 1)] += bin.power as f64;
    }
    let log_power = power.map(|value| (value + 1e-10).log10());
    // Bands more than 60 dB below the strongest are floored: their level is numerical leakage
    // (nearly empty bands of a pure tone), not a change of sound.
    let floor = log_power.iter().copied().fold(f64::MIN, f64::max) - BAND_DYNAMIC_RANGE;
    log_power.map(|value| value.max(floor))
}

/// Dynamic range kept in `band_log_power`, in log10 units (60 dB).
const BAND_DYNAMIC_RANGE: f64 = 6.0;

fn spectral_change(left: &AcousticFrame, right: &AcousticFrame) -> f64 {
    left.band_log_power
        .iter()
        .zip(&right.band_log_power)
        .map(|(a, b)| (a - b) * (a - b))
        .sum::<f64>()
        .sqrt()
}

/// Prolongations as sustained sounds: runs of consecutive frames with energy above
/// `energy_threshold` whose spectrum changes by less than `STATIONARY_MAX_CHANGE` from the
/// previous frame, lasting at least `STATIONARY_MIN_SECONDS`. Audio alone cannot tell a
/// prolonged sound from a sung or deliberately sustained one; the event says so.
fn detect_stationary_prolongations(
    frames: &[AcousticFrame],
    speech_spans: &[audio_analysis_speakers::SpeechSpan],
    onsets: &[Onset],
    request: &AnalyzeSpeechRequest,
    energy_threshold: f64,
) -> Vec<StutterEvent> {
    let mut runs = Vec::new();
    let mut start = None;
    for index in 0..=frames.len() {
        let stationary = index < frames.len()
            && index > 0
            && frames[index].rms > energy_threshold
            && spectral_change(&frames[index - 1], &frames[index]) < STATIONARY_MAX_CHANGE;
        match (stationary, start) {
            (true, None) => start = Some(index),
            (false, Some(first)) => {
                runs.push(first..index);
                start = None;
            }
            _ => {}
        }
    }
    let hop = frames
        .get(1)
        .map_or(0.01, |frame| frame.start_seconds - frames[0].start_seconds);
    let mut used_ids = HashSet::new();
    let mut events = Vec::new();
    for run in runs {
        // Each stationary frame continues the sound of the frame before it.
        let duration = run.len() as f64 * hop;
        if duration + 1e-9 < STATIONARY_MIN_SECONDS {
            continue;
        }
        let run_frames = &frames[run.start - 1..run.end];
        let start_seconds = run_frames[0].start_seconds;
        let end_seconds = run_frames[run_frames.len() - 1].end_seconds;
        let mut supporting = speech_spans
            .iter()
            .enumerate()
            .filter(|(_, span)| {
                overlaps(
                    start_seconds,
                    end_seconds,
                    span.start_seconds,
                    span.end_seconds,
                )
            })
            .map(|(index, _)| speech_id(index))
            .collect::<Vec<_>>();
        if supporting.is_empty() {
            supporting.push(AUDIO_OBSERVATION_ID.to_string());
        }
        let (onset_ids, run_onsets): (Vec<String>, Vec<&Onset>) = onsets
            .iter()
            .enumerate()
            .filter(|(_, onset)| {
                onset.timestamp_seconds >= start_seconds && onset.timestamp_seconds <= end_seconds
            })
            .map(|(index, onset)| (onset_id(index), onset))
            .unzip();
        let mut id = format!("prolongation:{}", supporting[0]);
        let mut suffix = 1;
        while !used_ids.insert(id.clone()) {
            id = format!("prolongation:{}:{suffix}", supporting[0]);
            suffix += 1;
        }
        supporting.extend(onset_ids);
        let pitch_values = run_frames
            .iter()
            .filter_map(|frame| frame.pitch_hz)
            .collect::<Vec<_>>();
        let pitch_stability = stability_score(&pitch_values);
        let changes = run_frames
            .windows(2)
            .map(|pair| spectral_change(&pair[0], &pair[1]))
            .collect::<Vec<_>>();
        let transcript_support = request
            .segments
            .iter()
            .filter(|segment| {
                segment.is_final
                    && overlaps(
                        start_seconds,
                        end_seconds,
                        segment.start_seconds,
                        segment.end_seconds,
                    )
            })
            .any(|segment| transcript_has_prolongation(&segment.text));
        let confidence = (0.6_f64
            + if duration >= 0.7 { 0.15 } else { 0.0 }
            + if transcript_support { 0.1 } else { 0.0 })
        .min(0.95_f64) as f32;
        events.push(StutterEvent {
            kind: StutterKind::Prolongation,
            start_seconds,
            end_seconds,
            text: nearest_text_at(&request.segments, start_seconds, end_seconds)
                .unwrap_or_else(|| "sustained sound".to_string()),
            detail: format!("{duration:.1}s sustained sound"),
            confidence,
            source: Some(EventSource::Acoustic),
            acoustic_evidence: Some(AcousticEvidence {
                energy_rms: Some(mean_refs(&run_frames.iter().collect::<Vec<_>>(), |frame| {
                    frame.rms
                })),
                onset_count: Some(run_onsets.len()),
                onset_rate: Some(run_onsets.len() as f64 / duration.max(0.001)),
                pitch_mean_hz: (!pitch_values.is_empty()).then(|| mean(&pitch_values)),
                pitch_stability,
                spectral_centroid_hz: Some(mean(
                    &run_frames
                        .iter()
                        .map(|frame| frame.spectral_centroid_hz)
                        .collect::<Vec<_>>(),
                )),
                zero_crossing_rate: Some(mean(
                    &run_frames
                        .iter()
                        .map(|frame| frame.zero_crossing_rate)
                        .collect::<Vec<_>>(),
                )),
                ..AcousticEvidence::default()
            }),
            evidence: Some(EventEvidence::new(
                id,
                supporting,
                format!(
                    "{duration:.2} s in which the spectrum changes by at most {:.2} (log10 band power) per 10 ms frame, longer than the {STATIONARY_MIN_SECONDS:.2} s threshold for one sustained sound{}. Audio alone cannot tell a prolonged sound from a sung or deliberately held one.",
                    changes.iter().copied().fold(0.0, f64::max),
                    if transcript_support {
                        "; an overlapping final transcript segment contains a stretched word"
                    } else {
                        ""
                    },
                ),
            )),
        });
    }
    events
}

fn detect_acoustic_prolongations(
    frames: &[AcousticFrame],
    speech_spans: &[audio_analysis_speakers::SpeechSpan],
    onsets: &[Onset],
    request: &AnalyzeSpeechRequest,
) -> Vec<StutterEvent> {
    let mut events = Vec::new();
    for (span_index, span) in speech_spans.iter().enumerate() {
        let duration = span.duration_seconds();
        if duration < 0.45 {
            continue;
        }
        let (span_onset_ids, span_onsets): (Vec<String>, Vec<&Onset>) = onsets
            .iter()
            .enumerate()
            .filter(|(_, onset)| {
                onset.timestamp_seconds >= span.start_seconds
                    && onset.timestamp_seconds <= span.end_seconds
            })
            .map(|(index, onset)| (onset_id(index), onset))
            .unzip();
        let span_frames = frames
            .iter()
            .filter(|frame| {
                frame.start_seconds >= span.start_seconds && frame.end_seconds <= span.end_seconds
            })
            .collect::<Vec<_>>();
        let pitch_values = span_frames
            .iter()
            .filter_map(|frame| frame.pitch_hz)
            .collect::<Vec<_>>();
        let pitch_stability = stability_score(&pitch_values).or_else(|| {
            let centroids = span_frames
                .iter()
                .map(|frame| frame.spectral_centroid_hz)
                .collect::<Vec<_>>();
            stability_score(&centroids)
        });
        let transcript_support = request
            .segments
            .iter()
            .filter(|segment| {
                segment.is_final
                    && overlaps(
                        span.start_seconds,
                        span.end_seconds,
                        segment.start_seconds,
                        segment.end_seconds,
                    )
            })
            .any(|segment| transcript_has_prolongation(&segment.text));
        let stable = pitch_stability.unwrap_or(0.0) >= 0.55;
        if span_onsets.len() > 1 && !stable {
            continue;
        }
        let confidence = (0.6_f64
            + if duration >= 0.7 { 0.15 } else { 0.0 }
            + if stable { 0.1 } else { 0.0 }
            + if transcript_support { 0.1 } else { 0.0 })
        .min(0.95_f64) as f32;
        events.push(StutterEvent {
            kind: StutterKind::Prolongation,
            start_seconds: span.start_seconds,
            end_seconds: span.end_seconds,
            text: nearest_text_at(&request.segments, span.start_seconds, span.end_seconds)
                .unwrap_or_else(|| "voiced stretch".to_string()),
            detail: format!("{duration:.1}s stable voiced stretch"),
            confidence,
            source: Some(EventSource::Acoustic),
            acoustic_evidence: Some(AcousticEvidence {
                energy_rms: Some(span.score as f64),
                onset_count: Some(span_onsets.len()),
                onset_rate: Some(span_onsets.len() as f64 / duration.max(0.001)),
                pitch_mean_hz: (!pitch_values.is_empty()).then(|| mean(&pitch_values)),
                pitch_stability,
                spectral_centroid_hz: Some(mean_refs(&span_frames, |frame| {
                    frame.spectral_centroid_hz
                })),
                zero_crossing_rate: Some(mean_refs(&span_frames, |frame| frame.zero_crossing_rate)),
                ..AcousticEvidence::default()
            }),
            evidence: Some(EventEvidence::new(
                format!("prolongation:{}", speech_id(span_index)),
                std::iter::once(speech_id(span_index))
                    .chain(span_onset_ids)
                    .collect(),
                format!(
                    "{duration:.2} s speech-activity interval with {} onset(s){}{}.",
                    span_onsets.len(),
                    if stable {
                        "; pitch or spectral centroid stays stable"
                    } else {
                        ""
                    },
                    if transcript_support {
                        "; an overlapping final transcript segment contains a stretched word"
                    } else {
                        ""
                    },
                ),
            )),
        });
    }
    events
}

fn detect_acoustic_repetitions(
    frames: &[AcousticFrame],
    onsets: &[Onset],
    request: &AnalyzeSpeechRequest,
) -> Vec<StutterEvent> {
    let mut events = Vec::new();
    let mut index = 0;
    while index < onsets.len() {
        let mut end = index + 1;
        while end < onsets.len() && end - index < 5 {
            let interval = onsets[end].timestamp_seconds - onsets[end - 1].timestamp_seconds;
            if !(0.08..=0.35).contains(&interval) {
                break;
            }
            end += 1;
        }
        let cluster = &onsets[index..end];
        if cluster.len() >= 2 {
            let start_seconds =
                (cluster[0].timestamp_seconds - 0.04).max(request.audio_start_seconds);
            let end_seconds = cluster[cluster.len() - 1].timestamp_seconds + 0.12;
            let duration = (end_seconds - start_seconds).max(0.001);
            let intervals = cluster
                .windows(2)
                .map(|pair| pair[1].timestamp_seconds - pair[0].timestamp_seconds)
                .collect::<Vec<_>>();
            let regular = stddev(&intervals) <= 0.08;
            let supported_by_transcript = request.segments.iter().any(|segment| {
                segment.is_final
                    && overlaps(
                        start_seconds,
                        end_seconds,
                        segment.start_seconds,
                        segment.end_seconds,
                    )
                    && has_repeated_transcript_token(&segment.text)
            });
            let strength_values = cluster
                .iter()
                .map(|onset| onset.strength as f64)
                .collect::<Vec<_>>();
            let mut confidence = 0.58_f64
                + if supported_by_transcript { 0.15 } else { 0.0 }
                + if regular { 0.1 } else { 0.0 };
            if mean(&strength_values) >= 0.08 {
                confidence += 0.1;
            }
            let event_frames = frames
                .iter()
                .filter(|frame| {
                    overlaps(
                        frame.start_seconds,
                        frame.end_seconds,
                        start_seconds,
                        end_seconds,
                    )
                })
                .collect::<Vec<_>>();
            let kind = if supported_by_transcript {
                StutterKind::WordRepetition
            } else {
                StutterKind::SoundRepetition
            };
            let prefix = if supported_by_transcript {
                "wordRepetition"
            } else {
                "soundRepetition"
            };
            events.push(StutterEvent {
                kind,
                start_seconds,
                end_seconds,
                text: nearest_text_at(&request.segments, start_seconds, end_seconds)
                    .unwrap_or_else(|| "repeated bursts".to_string()),
                detail: format!("{} repeated onset bursts", cluster.len()),
                confidence: confidence.min(0.95_f64) as f32,
                source: Some(EventSource::Acoustic),
                acoustic_evidence: Some(AcousticEvidence {
                    onset_count: Some(cluster.len()),
                    onset_rate: Some(cluster.len() as f64 / duration),
                    energy_rms: Some(mean_refs(&event_frames, |frame| frame.rms)),
                    spectral_centroid_hz: Some(mean_refs(&event_frames, |frame| {
                        frame.spectral_centroid_hz
                    })),
                    ..AcousticEvidence::default()
                }),
                evidence: Some(EventEvidence::new(
                    format!("{prefix}:{}", onset_id(index)),
                    (index..end).map(onset_id).collect(),
                    format!(
                        "{} onsets 0.08-0.35 s apart{}{}.",
                        cluster.len(),
                        if regular { " at regular intervals" } else { "" },
                        if supported_by_transcript {
                            "; an overlapping final transcript segment repeats a word"
                        } else {
                            ""
                        },
                    ),
                )),
            });
            index = end;
        } else {
            index += 1;
        }
    }
    events
}

fn resample_linear(samples: &[f32], sample_rate: u32, target_sample_rate: u32) -> Vec<f32> {
    if sample_rate == target_sample_rate {
        return samples.to_vec();
    }
    let output_len =
        ((samples.len() as f64 * target_sample_rate as f64) / sample_rate as f64).round() as usize;
    let ratio = sample_rate as f64 / target_sample_rate as f64;
    (0..output_len.max(1))
        .map(|index| {
            let source_index = index as f64 * ratio;
            let left = source_index.floor() as usize;
            let right = (left + 1).min(samples.len().saturating_sub(1));
            let fraction = (source_index - left as f64) as f32;
            samples.get(left).copied().unwrap_or_default() * (1.0 - fraction)
                + samples.get(right).copied().unwrap_or_default() * fraction
        })
        .collect()
}

fn zero_crossing_rate(samples: &[f32]) -> f64 {
    if samples.len() < 2 {
        return 0.0;
    }
    let crossings = samples
        .windows(2)
        .filter(|pair| (pair[0] >= 0.0) != (pair[1] >= 0.0))
        .count();
    crossings as f64 / (samples.len() - 1) as f64
}

fn nearest_text_after(segments: &[TranscriptSegmentInput], seconds: f64) -> Option<String> {
    segments
        .iter()
        .filter(|segment| segment.is_final && segment.start_seconds >= seconds)
        .min_by(|left, right| left.start_seconds.total_cmp(&right.start_seconds))
        .map(|segment| segment.text.clone())
}

fn nearest_text_at(
    segments: &[TranscriptSegmentInput],
    start_seconds: f64,
    end_seconds: f64,
) -> Option<String> {
    segments
        .iter()
        .find(|segment| {
            segment.is_final
                && overlaps(
                    start_seconds,
                    end_seconds,
                    segment.start_seconds,
                    segment.end_seconds,
                )
        })
        .map(|segment| segment.text.clone())
}

fn transcript_has_prolongation(text: &str) -> bool {
    text.split_whitespace().any(|word| {
        let normalized = normalize_token(word);
        longest_character_run(&normalized) >= 4 || word.matches('-').count() >= 2
    })
}

fn has_repeated_transcript_token(text: &str) -> bool {
    let tokens = text
        .split_whitespace()
        .map(normalize_token)
        .filter(|token| !token.is_empty())
        .collect::<Vec<_>>();
    tokens.windows(2).any(|pair| pair[0] == pair[1])
}

fn percentile(values: &[f64], quantile: f64) -> f64 {
    if values.is_empty() {
        return 0.0;
    }
    let mut sorted = values.to_vec();
    sorted.sort_by(f64::total_cmp);
    let index = ((sorted.len() as f64) * quantile)
        .floor()
        .clamp(0.0, (sorted.len() - 1) as f64) as usize;
    sorted[index]
}

fn median(values: &[f64]) -> f64 {
    percentile(values, 0.5)
}

fn mad(values: &[f64]) -> f64 {
    let center = median(values);
    let deviations = values
        .iter()
        .map(|value| (value - center).abs())
        .collect::<Vec<_>>();
    median(&deviations)
}

fn mean(values: &[f64]) -> f64 {
    if values.is_empty() {
        0.0
    } else {
        values.iter().sum::<f64>() / values.len() as f64
    }
}

fn mean_refs<T>(values: &[&T], map: impl Fn(&T) -> f64) -> f64 {
    if values.is_empty() {
        0.0
    } else {
        values.iter().map(|value| map(*value)).sum::<f64>() / values.len() as f64
    }
}

fn stddev(values: &[f64]) -> f64 {
    if values.len() < 2 {
        return 0.0;
    }
    let center = mean(values);
    (values
        .iter()
        .map(|value| (value - center).powi(2))
        .sum::<f64>()
        / values.len() as f64)
        .sqrt()
}

fn stability_score(values: &[f64]) -> Option<f64> {
    if values.len() < 3 {
        return None;
    }
    let center = mean(values).abs().max(1.0);
    Some((1.0 - (stddev(values) / center)).clamp(0.0, 1.0))
}
