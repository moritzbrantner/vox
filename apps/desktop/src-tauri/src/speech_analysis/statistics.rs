//! Rates, block totals, per-segment rows and severity, computed from the final events.

use super::report::{
    BlockerStats, ChunkAnalysis, PauseInput, Severity, SpeechStats, StutterEvent, StutterKind,
    TranscriptSegmentInput,
};
use super::transcript::{is_filler, timed_tokens};
use super::{overlap_seconds, overlaps};

pub(super) fn speech_stats(
    total_duration_seconds: f64,
    speaking_duration_seconds: f64,
    pauses: &[PauseInput],
    word_count: usize,
    stutter_count: usize,
    chunk_count: usize,
) -> SpeechStats {
    let pause_duration_seconds = pauses
        .iter()
        .map(|pause| (pause.end_seconds - pause.start_seconds).max(0.0))
        .sum::<f64>();
    speech_stats_from_totals(
        total_duration_seconds,
        speaking_duration_seconds,
        pause_duration_seconds,
        word_count,
        stutter_count,
        chunk_count,
    )
}

/// `speech_stats` from the summed pause duration.
pub(crate) fn speech_stats_from_totals(
    total_duration_seconds: f64,
    speaking_duration_seconds: f64,
    pause_duration_seconds: f64,
    word_count: usize,
    stutter_count: usize,
    chunk_count: usize,
) -> SpeechStats {
    let minutes = (total_duration_seconds / 60.0).max(1.0 / 60.0);
    let speaking_minutes = (speaking_duration_seconds / 60.0).max(1.0 / 60.0);
    let event_density_per_100_words = if word_count == 0 {
        0.0
    } else {
        stutter_count as f64 / word_count as f64 * 100.0
    };
    SpeechStats {
        speaking_duration_seconds,
        pause_duration_seconds,
        words_per_minute: word_count as f64 / minutes,
        articulation_rate_wpm: word_count as f64 / speaking_minutes,
        mean_chunk_words: if chunk_count == 0 {
            0.0
        } else {
            word_count as f64 / chunk_count as f64
        },
        mean_chunk_duration_seconds: if chunk_count == 0 {
            0.0
        } else {
            speaking_duration_seconds / chunk_count as f64
        },
        event_density_per_100_words,
        fluency_percentage: if word_count == 0 {
            100.0
        } else {
            (100.0 - event_density_per_100_words).clamp(0.0, 100.0)
        },
    }
}

pub(crate) fn blocker_stats(events: &[StutterEvent], total_duration_seconds: f64) -> BlockerStats {
    let block_durations = events
        .iter()
        .filter(|event| event.kind == StutterKind::Block)
        .map(|event| (event.end_seconds - event.start_seconds).max(0.0))
        .collect::<Vec<_>>();
    let block_count = block_durations.len();
    let total_block_seconds = block_durations.iter().sum::<f64>();
    let minutes = (total_duration_seconds / 60.0).max(1.0 / 60.0);
    BlockerStats {
        block_count,
        total_block_seconds,
        average_block_seconds: if block_count == 0 {
            0.0
        } else {
            total_block_seconds / block_count as f64
        },
        longest_block_seconds: block_durations.into_iter().fold(0.0, f64::max),
        blocks_per_minute: block_count as f64 / minutes,
        blocked_time_percentage: if total_duration_seconds <= 0.0 {
            0.0
        } else {
            total_block_seconds / total_duration_seconds * 100.0
        },
    }
}

pub(super) fn chunk_analysis(
    segments: &[TranscriptSegmentInput],
    pauses: &[PauseInput],
    events: &[StutterEvent],
) -> Vec<ChunkAnalysis> {
    segments
        .iter()
        .filter(|segment| segment.is_final)
        .enumerate()
        .map(|(index, segment)| {
            let tokens = timed_tokens(index, segment);
            let word_count = tokens
                .iter()
                .filter(|token| !is_filler(&token.normalized))
                .count();
            let duration_seconds = (segment.end_seconds - segment.start_seconds).max(0.0);
            let chunk_events = events
                .iter()
                .filter(|event| event_applies_to_segment(event, segment))
                .collect::<Vec<_>>();
            let silent_pause_seconds = pauses
                .iter()
                .map(|pause| {
                    overlap_seconds(
                        pause.start_seconds,
                        pause.end_seconds,
                        segment.start_seconds,
                        segment.end_seconds,
                    )
                })
                .sum::<f64>();
            ChunkAnalysis {
                index,
                start_seconds: segment.start_seconds,
                end_seconds: segment.end_seconds,
                duration_seconds,
                text: segment.text.clone(),
                word_count,
                stutter_count: chunk_events.len(),
                block_count: chunk_events
                    .iter()
                    .filter(|event| event.kind == StutterKind::Block)
                    .count(),
                filler_count: chunk_events
                    .iter()
                    .filter(|event| event.kind == StutterKind::Filler)
                    .count(),
                words_per_minute: word_count as f64 / (duration_seconds / 60.0).max(1.0 / 60.0),
                silent_pause_seconds,
                average_confidence: segment_average_confidence(segment),
            }
        })
        .collect()
}

pub(crate) fn segment_average_confidence(segment: &TranscriptSegmentInput) -> Option<f32> {
    let values = [segment.confidence, segment.speaker_score]
        .into_iter()
        .flatten()
        .filter(|value| value.is_finite())
        .collect::<Vec<_>>();
    if values.is_empty() {
        None
    } else {
        Some(values.iter().sum::<f32>() / values.len() as f32)
    }
}

pub(crate) fn event_applies_to_segment(
    event: &StutterEvent,
    segment: &TranscriptSegmentInput,
) -> bool {
    overlaps(
        event.start_seconds,
        event.end_seconds,
        segment.start_seconds,
        segment.end_seconds,
    ) || (event.kind == StutterKind::Block
        && event.end_seconds <= segment.start_seconds
        && segment.start_seconds - event.end_seconds <= 1.0)
}

pub(crate) fn classify_severity(rate: f64, word_count: usize, stutter_count: usize) -> Severity {
    if stutter_count == 0 {
        return Severity::None;
    }
    let density = if word_count == 0 {
        0.0
    } else {
        stutter_count as f64 / word_count as f64
    };
    if rate >= 12.0 || density >= 0.18 {
        Severity::High
    } else if rate >= 6.0 || density >= 0.10 {
        Severity::Moderate
    } else {
        Severity::Mild
    }
}
