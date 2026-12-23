//! Clip-level classification metrics.

use std::collections::{HashMap, HashSet};

use serde::Serialize;
use stutter_tracker_lib::speech_analysis::StutterKind;

use crate::error::BenchmarkError;

pub(crate) const BENCHMARK_KINDS: [StutterKind; 5] = [
    StutterKind::WordRepetition,
    StutterKind::SoundRepetition,
    StutterKind::Prolongation,
    StutterKind::Block,
    StutterKind::Filler,
];

#[derive(Debug, Clone)]
pub(crate) struct BenchmarkClip {
    pub(crate) id: String,
    pub(crate) speaker_id: Option<String>,
    pub(crate) duration_seconds: f64,
    pub(crate) reference_kinds: Vec<StutterKind>,
    pub(crate) predicted_kinds: Vec<StutterKind>,
    /// Kinds the detector abstained on ("insufficient evidence"): neither a detection nor a
    /// negative. A reference positive it abstains on is a miss.
    pub(crate) abstained_kinds: Vec<StutterKind>,
    pub(crate) predicted_probabilities: Option<HashMap<StutterKind, f64>>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct KindMetrics {
    pub(crate) true_positive: usize,
    pub(crate) false_positive: usize,
    pub(crate) false_negative: usize,
    pub(crate) true_negative: usize,
    /// Clips the detector abstained on for this kind; reference positives among them are also
    /// counted as false negatives, reference negatives are neither true nor false negatives.
    pub(crate) abstained: usize,
    /// Share of clips with a decision (not abstained) for this kind.
    pub(crate) coverage: f64,
    pub(crate) precision: f64,
    pub(crate) recall: f64,
    pub(crate) f1: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct BenchmarkReport {
    pub(crate) clip_count: usize,
    pub(crate) speaker_count: usize,
    pub(crate) micro_precision: f64,
    pub(crate) micro_recall: f64,
    pub(crate) micro_f1: f64,
    pub(crate) macro_f1: f64,
    pub(crate) false_positive_clip_rate: f64,
    pub(crate) brier_score: Option<f64>,
    #[serde(serialize_with = "serialize_by_kind")]
    pub(crate) by_kind: HashMap<StutterKind, KindMetrics>,
}

pub(crate) fn evaluate_clips(clips: &[BenchmarkClip]) -> Result<BenchmarkReport, BenchmarkError> {
    evaluate_clip_refs(&clips.iter().collect::<Vec<_>>())
}

/// Same as `evaluate_clips`, over borrowed clips (bootstrap resamples repeat clips).
pub(crate) fn evaluate_clip_refs(
    clips: &[&BenchmarkClip],
) -> Result<BenchmarkReport, BenchmarkError> {
    let mut by_kind = BENCHMARK_KINDS
        .into_iter()
        .map(|kind| (kind, KindMetrics::default()))
        .collect::<HashMap<_, _>>();
    let score_calibration = clips
        .iter()
        .any(|clip| clip.predicted_probabilities.is_some());
    let mut false_positive_fluent_clips = 0_usize;
    let mut fluent_clip_count = 0_usize;
    let mut brier_sum = 0.0_f64;

    for clip in clips {
        if !clip.duration_seconds.is_finite() || clip.duration_seconds <= 0.0 {
            return Err(BenchmarkError::InvalidDuration(clip.id.clone()));
        }

        let references = clip.reference_kinds.iter().copied().collect::<HashSet<_>>();
        let predictions = clip.predicted_kinds.iter().copied().collect::<HashSet<_>>();
        let abstentions = clip.abstained_kinds.iter().copied().collect::<HashSet<_>>();
        // An abstention is not a detection, so it never flags a fluent clip.
        if references.is_empty() {
            fluent_clip_count += 1;
            if !predictions.is_empty() {
                false_positive_fluent_clips += 1;
            }
        }

        let probabilities = if score_calibration {
            Some(clip.predicted_probabilities.as_ref().ok_or_else(|| {
                BenchmarkError::IncompleteProbabilityVector {
                    clip_id: clip.id.clone(),
                }
            })?)
        } else {
            None
        };

        for kind in BENCHMARK_KINDS {
            let expected = references.contains(&kind);
            let predicted = predictions.contains(&kind);
            let metrics = by_kind
                .get_mut(&kind)
                .expect("all benchmark kinds are initialized");
            let abstained = !predicted && abstentions.contains(&kind);
            if abstained {
                metrics.abstained += 1;
            }
            match (expected, predicted) {
                (true, true) => metrics.true_positive += 1,
                (false, true) => metrics.false_positive += 1,
                (true, false) => metrics.false_negative += 1,
                (false, false) if !abstained => metrics.true_negative += 1,
                (false, false) => {}
            }

            if let Some(probabilities) = probabilities {
                let probability = probabilities.get(&kind).copied().ok_or_else(|| {
                    BenchmarkError::IncompleteProbabilityVector {
                        clip_id: clip.id.clone(),
                    }
                })?;
                if !probability.is_finite() || !(0.0..=1.0).contains(&probability) {
                    return Err(BenchmarkError::InvalidProbability {
                        clip_id: clip.id.clone(),
                        kind,
                    });
                }
                brier_sum += (probability - if expected { 1.0 } else { 0.0 }).powi(2);
            }
        }
    }

    let mut true_positive = 0_usize;
    let mut false_positive = 0_usize;
    let mut false_negative = 0_usize;
    for kind in BENCHMARK_KINDS {
        let metrics = by_kind
            .get_mut(&kind)
            .expect("all benchmark kinds are initialized");
        metrics.precision = ratio(
            metrics.true_positive,
            metrics.true_positive + metrics.false_positive,
        );
        metrics.recall = ratio(
            metrics.true_positive,
            metrics.true_positive + metrics.false_negative,
        );
        metrics.f1 = f1(metrics.precision, metrics.recall);
        metrics.coverage = ratio(clips.len() - metrics.abstained, clips.len());
        true_positive += metrics.true_positive;
        false_positive += metrics.false_positive;
        false_negative += metrics.false_negative;
    }

    let micro_precision = ratio(true_positive, true_positive + false_positive);
    let micro_recall = ratio(true_positive, true_positive + false_negative);
    let speaker_count = clips
        .iter()
        .filter_map(|clip| clip.speaker_id.as_deref())
        .collect::<HashSet<_>>()
        .len();

    Ok(BenchmarkReport {
        clip_count: clips.len(),
        speaker_count,
        micro_precision,
        micro_recall,
        micro_f1: f1(micro_precision, micro_recall),
        macro_f1: BENCHMARK_KINDS
            .into_iter()
            .map(|kind| by_kind.get(&kind).expect("benchmark kind exists").f1)
            .sum::<f64>()
            / BENCHMARK_KINDS.len() as f64,
        false_positive_clip_rate: ratio(false_positive_fluent_clips, fluent_clip_count),
        brier_score: score_calibration
            .then(|| ratio_f64(brier_sum, clips.len().saturating_mul(BENCHMARK_KINDS.len()))),
        by_kind,
    })
}

pub(crate) fn kind_name(kind: StutterKind) -> &'static str {
    match kind {
        StutterKind::WordRepetition => "wordRepetition",
        StutterKind::SoundRepetition => "soundRepetition",
        StutterKind::Prolongation => "prolongation",
        StutterKind::Block => "block",
        StutterKind::Filler => "filler",
    }
}

/// Kind order is fixed so identical runs serialize identically.
pub(crate) fn serialize_by_kind<S: serde::Serializer>(
    by_kind: &HashMap<StutterKind, KindMetrics>,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    serializer.collect_map(
        BENCHMARK_KINDS
            .into_iter()
            .filter_map(|kind| by_kind.get(&kind).map(|metrics| (kind_name(kind), metrics))),
    )
}

pub(crate) fn ratio(numerator: usize, denominator: usize) -> f64 {
    if denominator == 0 {
        0.0
    } else {
        numerator as f64 / denominator as f64
    }
}

pub(crate) fn ratio_f64(numerator: f64, denominator: usize) -> f64 {
    if denominator == 0 {
        0.0
    } else {
        numerator / denominator as f64
    }
}

pub(crate) fn f1(precision: f64, recall: f64) -> f64 {
    if precision + recall == 0.0 {
        0.0
    } else {
        2.0 * precision * recall / (precision + recall)
    }
}
