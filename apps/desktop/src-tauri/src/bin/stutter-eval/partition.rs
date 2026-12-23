//! Speaker-exclusive splits: no speaker is on both sides.

use std::collections::HashSet;

#[cfg(test)]
use crate::error::BenchmarkError;
use crate::metrics::BenchmarkClip;

pub(crate) const DEFAULT_EVALUATION_FRACTION: f64 = 0.2;

pub(crate) const PARTITION_SEED: &str = "sep28k-partition-v1";

#[cfg(test)]
pub(crate) fn speaker_safe_split(
    clips: &[BenchmarkClip],
    evaluation_fraction: f64,
    seed: &str,
) -> Result<(Vec<BenchmarkClip>, Vec<BenchmarkClip>), BenchmarkError> {
    if !evaluation_fraction.is_finite()
        || !(0.0..1.0).contains(&evaluation_fraction)
        || evaluation_fraction == 0.0
    {
        return Err(BenchmarkError::InvalidEvaluationFraction);
    }

    let mut train = Vec::new();
    let mut evaluation = Vec::new();
    for clip in clips {
        let speaker_id = clip
            .speaker_id
            .as_deref()
            .map(str::trim)
            .filter(|speaker| !speaker.is_empty())
            .ok_or(BenchmarkError::MissingSpeaker)?;
        let bucket = stable_hash(&format!("{seed}:{speaker_id}")) as f64 / 4_294_967_296.0;
        if bucket < evaluation_fraction {
            evaluation.push(clip.clone());
        } else {
            train.push(clip.clone());
        }
    }
    Ok((train, evaluation))
}

/// Every applicable reason. Quality flags are multi-label; a clip with no stuttering kind at the
/// threshold also needs an affirmative `NoStutteredWords` vote to count as fluent.
/// Speaker-exclusive split with a deterministic, non-empty held-out side: speakers are ranked by
/// a seeded hash and the lowest `ceil(fraction * speakers)` (at least one, never all) are held
/// out. Unlike independent hash bucketing, small corpora cannot end up with no held-out speaker.
pub(crate) fn held_out_speaker_split(
    clips: &[BenchmarkClip],
    evaluation_fraction: f64,
    seed: &str,
) -> (Vec<BenchmarkClip>, Vec<BenchmarkClip>) {
    let mut speakers = clips
        .iter()
        .filter_map(|clip| clip.speaker_id.as_deref())
        .collect::<HashSet<_>>()
        .into_iter()
        .collect::<Vec<_>>();
    speakers.sort_by_key(|speaker| (stable_hash(&format!("{seed}:{speaker}")), *speaker));
    let held_out_count = ((speakers.len() as f64 * evaluation_fraction).ceil() as usize)
        .clamp(1, speakers.len().saturating_sub(1).max(1));
    let held_out = speakers[..held_out_count]
        .iter()
        .copied()
        .collect::<HashSet<_>>();
    clips.iter().cloned().partition(|clip| {
        !clip
            .speaker_id
            .as_deref()
            .is_some_and(|speaker| held_out.contains(speaker))
    })
}

pub(crate) fn speaker_count(clips: &[BenchmarkClip]) -> usize {
    clips
        .iter()
        .filter_map(|clip| clip.speaker_id.as_deref())
        .collect::<HashSet<_>>()
        .len()
}

pub(crate) fn stable_hash(value: &str) -> u32 {
    let mut hash = 0x811c9dc5_u32;
    for byte in value.bytes() {
        hash ^= u32::from(byte);
        hash = hash.wrapping_mul(0x01000193);
    }
    hash
}
