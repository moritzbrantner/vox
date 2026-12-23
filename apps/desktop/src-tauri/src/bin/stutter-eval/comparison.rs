//! Paired candidate comparison (#76). Both detectors are scored on the same clips; every bootstrap
//! draw resamples the same speakers (or clips) for both, and the intervals are over the
//! differences candidate − baseline.

use std::collections::{BTreeMap, HashMap};

use serde::Serialize;
use stutter_tracker_lib::speech_analysis::StutterKind;

use crate::bootstrap::{percentile_interval, Interval, SplitMix64, BOOTSTRAP_RESAMPLES};
use crate::error::BenchmarkError;
use crate::metrics::{
    evaluate_clip_refs, evaluate_clips, kind_name, BenchmarkClip, BenchmarkReport, KindMetrics,
    BENCHMARK_KINDS,
};
use crate::partition::stable_hash;

pub(crate) const PAIRED_BOOTSTRAP_SEED: &str = "sep28k-paired-bootstrap-v1";

/// Where a candidate is compared: the training partition while developing it, the protected
/// held-out partition once per candidate version (promotion criterion 1).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) enum ComparisonPartition {
    Train,
    HeldOut,
}

/// What makes two runs comparable (promotion criterion 4).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ComparisonInputs {
    pub(crate) labels_sha256: String,
    pub(crate) speaker_mapping_sha256: Option<String>,
    pub(crate) scored_audio_sha256: Option<String>,
    pub(crate) vote_threshold: u8,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct CandidateComparison {
    pub(crate) candidate: &'static str,
    pub(crate) partition: ComparisonPartition,
    pub(crate) paired: PairedComparison,
    /// The candidate on the robustness challenge set (the existing detector is `challenge`).
    pub(crate) challenge_candidate: Option<BenchmarkReport>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct PairedComparison {
    pub(crate) clip_count: usize,
    pub(crate) resampling_unit: &'static str,
    pub(crate) resamples: usize,
    pub(crate) seed: &'static str,
    pub(crate) baseline: BenchmarkReport,
    pub(crate) candidate: BenchmarkReport,
    /// Candidate − baseline, point estimate and paired 95% interval (null with fewer than two
    /// resampling units, or when no draw defined the metric).
    pub(crate) macro_f1: Difference,
    pub(crate) micro_f1: Difference,
    pub(crate) false_positive_clip_rate: Difference,
    pub(crate) f1_by_kind: BTreeMap<String, Difference>,
    /// Over draws in which both detectors predicted the kind at least once.
    pub(crate) precision_by_kind: BTreeMap<String, Difference>,
    /// Kinds the candidate abstains on: the recall it gives up and its coverage.
    pub(crate) coverage_cost: BTreeMap<String, CoverageCost>,
    pub(crate) promotion: Promotion,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub(crate) struct Difference {
    pub(crate) estimate: f64,
    pub(crate) interval: Option<Interval>,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct CoverageCost {
    pub(crate) baseline_recall: f64,
    pub(crate) candidate_recall: f64,
    pub(crate) coverage: f64,
    pub(crate) abstained_clips: usize,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Promotion {
    /// "abstention" for a candidate that abstains on some clip (owner rule of #27, Q3),
    /// otherwise "macroF1" (STUTTER_BENCH.md criteria 2–3).
    pub(crate) rule: &'static str,
    pub(crate) criteria: Vec<Criterion>,
    pub(crate) promoted: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Criterion {
    pub(crate) name: &'static str,
    pub(crate) met: bool,
    pub(crate) detail: String,
}

pub(crate) fn paired_comparison(
    (baseline_inputs, baseline): (&ComparisonInputs, &[BenchmarkClip]),
    (candidate_inputs, candidate): (&ComparisonInputs, &[BenchmarkClip]),
) -> Result<PairedComparison, BenchmarkError> {
    if baseline_inputs.labels_sha256 != candidate_inputs.labels_sha256 {
        return Err(BenchmarkError::IncomparableRuns("the label file"));
    }
    if baseline_inputs.speaker_mapping_sha256 != candidate_inputs.speaker_mapping_sha256 {
        return Err(BenchmarkError::IncomparableRuns("the speaker mapping"));
    }
    if baseline_inputs.scored_audio_sha256 != candidate_inputs.scored_audio_sha256 {
        return Err(BenchmarkError::IncomparableRuns("the scored audio"));
    }
    if baseline_inputs.vote_threshold != candidate_inputs.vote_threshold {
        return Err(BenchmarkError::IncomparableRuns("the vote threshold"));
    }
    if baseline.len() != candidate.len()
        || baseline.iter().zip(candidate).any(|(left, right)| {
            left.id != right.id
                || left.speaker_id != right.speaker_id
                || left.reference_kinds != right.reference_kinds
        })
    {
        return Err(BenchmarkError::IncomparableRuns("the scored clip set"));
    }

    let baseline_report = evaluate_clips(baseline)?;
    let candidate_report = evaluate_clips(candidate)?;

    let by_speaker = baseline.iter().all(|clip| clip.speaker_id.is_some());
    let mut groups: BTreeMap<&str, Vec<usize>> = BTreeMap::new();
    for (index, clip) in baseline.iter().enumerate() {
        let key = if by_speaker {
            clip.speaker_id.as_deref().unwrap_or_default()
        } else {
            clip.id.as_str()
        };
        groups.entry(key).or_default().push(index);
    }
    let groups = groups.into_values().collect::<Vec<_>>();

    let mut macro_f1 = Vec::new();
    let mut micro_f1 = Vec::new();
    let mut fluent = Vec::new();
    let mut f1_by_kind: HashMap<StutterKind, Vec<f64>> = HashMap::new();
    let mut precision_by_kind: HashMap<StutterKind, Vec<f64>> = HashMap::new();
    if groups.len() >= 2 {
        let mut rng = SplitMix64::new(u64::from(stable_hash(PAIRED_BOOTSTRAP_SEED)));
        let mut left = Vec::with_capacity(baseline.len());
        let mut right = Vec::with_capacity(candidate.len());
        for _ in 0..BOOTSTRAP_RESAMPLES {
            left.clear();
            right.clear();
            for _ in 0..groups.len() {
                for &index in &groups[rng.below(groups.len())] {
                    left.push(&baseline[index]);
                    right.push(&candidate[index]);
                }
            }
            let base = evaluate_clip_refs(&left)?;
            let cand = evaluate_clip_refs(&right)?;
            macro_f1.push(cand.macro_f1 - base.macro_f1);
            micro_f1.push(cand.micro_f1 - base.micro_f1);
            if left.iter().any(|clip| clip.reference_kinds.is_empty()) {
                fluent.push(cand.false_positive_clip_rate - base.false_positive_clip_rate);
            }
            for kind in BENCHMARK_KINDS {
                if left.iter().any(|clip| clip.reference_kinds.contains(&kind)) {
                    f1_by_kind
                        .entry(kind)
                        .or_default()
                        .push(cand.by_kind[&kind].f1 - base.by_kind[&kind].f1);
                }
                let predicted = |report: &BenchmarkReport| {
                    let metrics = &report.by_kind[&kind];
                    metrics.true_positive + metrics.false_positive > 0
                };
                if predicted(&base) && predicted(&cand) {
                    precision_by_kind
                        .entry(kind)
                        .or_default()
                        .push(cand.by_kind[&kind].precision - base.by_kind[&kind].precision);
                }
            }
        }
    }
    let interval = |values: Vec<f64>| (!values.is_empty()).then(|| percentile_interval(values));
    let difference = |estimate: f64, values: Vec<f64>| Difference {
        estimate,
        interval: interval(values),
    };
    let kind_differences = |mut draws: HashMap<StutterKind, Vec<f64>>,
                            metric: fn(&KindMetrics) -> f64| {
        BENCHMARK_KINDS
            .into_iter()
            .map(|kind| {
                (
                    kind_name(kind).to_owned(),
                    difference(
                        metric(&candidate_report.by_kind[&kind])
                            - metric(&baseline_report.by_kind[&kind]),
                        draws.remove(&kind).unwrap_or_default(),
                    ),
                )
            })
            .collect::<BTreeMap<_, _>>()
    };
    let f1_by_kind = kind_differences(f1_by_kind, |metrics| metrics.f1);
    let precision_by_kind = kind_differences(precision_by_kind, |metrics| metrics.precision);
    let macro_f1 = difference(
        candidate_report.macro_f1 - baseline_report.macro_f1,
        macro_f1,
    );
    let micro_f1 = difference(
        candidate_report.micro_f1 - baseline_report.micro_f1,
        micro_f1,
    );
    let false_positive_clip_rate = difference(
        candidate_report.false_positive_clip_rate - baseline_report.false_positive_clip_rate,
        fluent,
    );
    let coverage_cost = BENCHMARK_KINDS
        .into_iter()
        // Only abstentions the candidate adds cost coverage; both detectors may withhold a kind.
        .filter(|kind| {
            candidate_report.by_kind[kind].abstained > baseline_report.by_kind[kind].abstained
        })
        .map(|kind| {
            let cand = &candidate_report.by_kind[&kind];
            (
                kind_name(kind).to_owned(),
                CoverageCost {
                    baseline_recall: baseline_report.by_kind[&kind].recall,
                    candidate_recall: cand.recall,
                    coverage: cand.coverage,
                    abstained_clips: cand.abstained,
                },
            )
        })
        .collect::<BTreeMap<_, _>>();
    let promotion = promotion_decision(
        &macro_f1,
        &false_positive_clip_rate,
        &f1_by_kind,
        &precision_by_kind,
        &coverage_cost,
    );
    Ok(PairedComparison {
        clip_count: baseline.len(),
        resampling_unit: if by_speaker { "speaker" } else { "clip" },
        resamples: BOOTSTRAP_RESAMPLES,
        seed: PAIRED_BOOTSTRAP_SEED,
        baseline: baseline_report,
        candidate: candidate_report,
        macro_f1,
        micro_f1,
        false_positive_clip_rate,
        f1_by_kind,
        precision_by_kind,
        coverage_cost,
        promotion,
    })
}

/// The interval lies entirely below zero: a regression beyond what the uncertainty allows.
pub(crate) fn regresses(difference: &Difference) -> bool {
    difference
        .interval
        .is_some_and(|interval| interval.upper < 0.0)
}

pub(crate) fn describe(difference: &Difference) -> String {
    match difference.interval {
        Some(interval) => format!(
            "{:+.4} (95% interval {:+.4} to {:+.4})",
            difference.estimate, interval.lower, interval.upper
        ),
        None => format!("{:+.4} (no interval)", difference.estimate),
    }
}

/// Promotion criteria of STUTTER_BENCH.md. An abstaining candidate is judged by the owner's
/// rule for #27 (2026-10-25): the fluent false-positive rate drops with a paired interval that
/// excludes zero, no other kind's precision or F1 regresses beyond its interval, and the recall
/// given up is reported as a coverage cost. Otherwise the macro-F1 rule applies.
pub(crate) fn promotion_decision(
    macro_f1: &Difference,
    fluent: &Difference,
    f1_by_kind: &BTreeMap<String, Difference>,
    precision_by_kind: &BTreeMap<String, Difference>,
    coverage_cost: &BTreeMap<String, CoverageCost>,
) -> Promotion {
    let mut criteria = Vec::new();
    let abstaining = !coverage_cost.is_empty();
    if abstaining {
        criteria.push(Criterion {
            name: "fluentFalsePositiveRateDrops",
            met: fluent.estimate < 0.0
                && fluent.interval.is_some_and(|interval| interval.upper < 0.0),
            detail: describe(fluent),
        });
    } else {
        criteria.push(Criterion {
            name: "macroF1Improves",
            met: macro_f1.estimate > 0.0
                && macro_f1
                    .interval
                    .is_some_and(|interval| interval.lower > 0.0),
            detail: describe(macro_f1),
        });
        criteria.push(Criterion {
            name: "fluentFalsePositiveRateDoesNotRegress",
            // A higher fluent false-positive rate is worse.
            met: !fluent.interval.is_some_and(|interval| interval.lower > 0.0),
            detail: describe(fluent),
        });
    }
    // Abstained kinds give up recall by design; that is the reported coverage cost, not a
    // regression. Every other kind must hold its F1 and precision.
    for (kind, difference) in f1_by_kind {
        if coverage_cost.contains_key(kind) {
            continue;
        }
        let precision = &precision_by_kind[kind];
        criteria.push(Criterion {
            name: "noKindRegresses",
            met: !regresses(difference) && !regresses(precision),
            detail: format!(
                "{kind}: F1 {}; precision {}",
                describe(difference),
                describe(precision)
            ),
        });
    }
    for (kind, cost) in coverage_cost {
        criteria.push(Criterion {
            name: "coverageCostReported",
            met: true,
            detail: format!(
                "{kind}: recall {:.4} -> {:.4}, coverage {:.4} ({} clips abstained)",
                cost.baseline_recall, cost.candidate_recall, cost.coverage, cost.abstained_clips
            ),
        });
    }
    criteria.push(Criterion {
        name: "comparableInputs",
        met: true,
        detail: "identical label, mapping and scored-audio hashes and vote threshold".to_owned(),
    });
    let promoted = criteria.iter().all(|criterion| criterion.met);
    Promotion {
        rule: if abstaining { "abstention" } else { "macroF1" },
        criteria,
        promoted,
    }
}
