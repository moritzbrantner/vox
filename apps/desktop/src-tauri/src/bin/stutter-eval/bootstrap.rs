//! Percentile bootstrap intervals from a seeded generator.

use std::collections::BTreeMap;

use serde::Serialize;

use crate::error::BenchmarkError;
use crate::metrics::{evaluate_clip_refs, kind_name, BenchmarkClip, BENCHMARK_KINDS};
use crate::partition::stable_hash;

pub(crate) const BOOTSTRAP_RESAMPLES: usize = 1_000;

pub(crate) const BOOTSTRAP_SEED: &str = "sep28k-bootstrap-v1";

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct MetricIntervals {
    /// "speaker" when every clip has a verified speaker (cluster bootstrap), otherwise "clip".
    pub(crate) resampling_unit: &'static str,
    pub(crate) resamples: usize,
    pub(crate) seed: &'static str,
    pub(crate) micro_f1: Interval,
    pub(crate) macro_f1: Interval,
    /// Over draws that contain at least one fluent clip; null if none did.
    pub(crate) false_positive_clip_rate: Option<Interval>,
    /// Per kind, over draws with at least one reference positive; null if none had one.
    pub(crate) f1_by_kind: BTreeMap<String, Option<Interval>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub(crate) struct Interval {
    pub(crate) lower: f64,
    pub(crate) upper: f64,
}

/// Percentile bootstrap (95%) of the main metrics. Resamples speakers with replacement when
/// every clip has a verified speaker (clips of one speaker are not independent), otherwise clips.
pub(crate) fn bootstrap_intervals(
    clips: &[BenchmarkClip],
) -> Result<Option<MetricIntervals>, BenchmarkError> {
    if clips.is_empty() {
        return Ok(None);
    }
    let by_speaker = clips.iter().all(|clip| clip.speaker_id.is_some());
    let mut groups: BTreeMap<&str, Vec<&BenchmarkClip>> = BTreeMap::new();
    for clip in clips {
        let key = if by_speaker {
            clip.speaker_id.as_deref().unwrap_or_default()
        } else {
            clip.id.as_str()
        };
        groups.entry(key).or_default().push(clip);
    }
    let groups = groups.into_values().collect::<Vec<_>>();
    // One resampling unit gives a zero-width interval that only looks certain.
    if groups.len() < 2 {
        return Ok(None);
    }
    let mut rng = SplitMix64::new(u64::from(stable_hash(BOOTSTRAP_SEED)));
    let mut micro = Vec::with_capacity(BOOTSTRAP_RESAMPLES);
    let mut macro_f1 = Vec::with_capacity(BOOTSTRAP_RESAMPLES);
    let mut fluent = Vec::with_capacity(BOOTSTRAP_RESAMPLES);
    let mut per_kind: BTreeMap<String, Vec<f64>> = BTreeMap::new();
    let mut sample = Vec::with_capacity(clips.len());
    for _ in 0..BOOTSTRAP_RESAMPLES {
        sample.clear();
        for _ in 0..groups.len() {
            sample.extend(groups[rng.below(groups.len())].iter().copied());
        }
        let report = evaluate_clip_refs(&sample)?;
        micro.push(report.micro_f1);
        macro_f1.push(report.macro_f1);
        // A rate or F1 with a zero denominator is undefined, not perfect or zero: skip the draw.
        if sample.iter().any(|clip| clip.reference_kinds.is_empty()) {
            fluent.push(report.false_positive_clip_rate);
        }
        for kind in BENCHMARK_KINDS {
            let values = per_kind.entry(kind_name(kind).to_owned()).or_default();
            if sample
                .iter()
                .any(|clip| clip.reference_kinds.contains(&kind))
            {
                values.push(report.by_kind[&kind].f1);
            }
        }
    }
    Ok(Some(MetricIntervals {
        resampling_unit: if by_speaker { "speaker" } else { "clip" },
        resamples: BOOTSTRAP_RESAMPLES,
        seed: BOOTSTRAP_SEED,
        micro_f1: percentile_interval(micro),
        macro_f1: percentile_interval(macro_f1),
        false_positive_clip_rate: (!fluent.is_empty()).then(|| percentile_interval(fluent)),
        f1_by_kind: per_kind
            .into_iter()
            .map(|(kind, values)| {
                (
                    kind,
                    (!values.is_empty()).then(|| percentile_interval(values)),
                )
            })
            .collect(),
    }))
}

pub(crate) fn percentile_interval(mut values: Vec<f64>) -> Interval {
    values.sort_by(f64::total_cmp);
    let at = |quantile: f64| values[((values.len() - 1) as f64 * quantile).round() as usize];
    Interval {
        lower: at(0.025),
        upper: at(0.975),
    }
}

/// Small deterministic PRNG for resampling (no external dependency).
pub(crate) struct SplitMix64(u64);

impl SplitMix64 {
    pub(crate) fn new(seed: u64) -> Self {
        Self(seed)
    }

    pub(crate) fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut value = self.0;
        value = (value ^ (value >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        value = (value ^ (value >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        value ^ (value >> 31)
    }

    pub(crate) fn below(&mut self, bound: usize) -> usize {
        (self.next() % bound as u64) as usize
    }
}
