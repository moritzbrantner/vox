//! The corpus runner. Reads a SEP-28k label CSV and locally provided clip audio, runs the
//! existing detector and emits a scored report. It never downloads corpus media.

use std::collections::{BTreeMap, HashSet};
use std::path::PathBuf;

use serde::Serialize;
use sha2::{Digest, Sha256};

use crate::bootstrap::{bootstrap_intervals, MetricIntervals};
use crate::comparison::{
    paired_comparison, CandidateComparison, ComparisonInputs, ComparisonPartition,
};
use crate::detection::{score_clip, Candidate, ClipOutcome};
use crate::error::BenchmarkError;
use crate::metrics::{evaluate_clips, kind_name, BenchmarkClip, BenchmarkReport, BENCHMARK_KINDS};
use crate::partition::{
    held_out_speaker_split, speaker_count, stable_hash, DEFAULT_EVALUATION_FRACTION, PARTITION_SEED,
};
use crate::revision::DetectorRevision;
use crate::sep28k::{
    exclusion_reasons, normalize_sep28k_row, parse_csv, parse_speaker_mapping, read_file,
    validate_sep28k_votes, CHALLENGE_REASONS, SEP28K_REQUIRED_COLUMNS,
};

pub(crate) const ERROR_SAMPLE_SEED: &str = "sep28k-error-review-v1";

pub(crate) const ERROR_SAMPLE_PER_KIND: usize = 10;

pub(crate) const LISTED_ID_LIMIT: usize = 20;

#[derive(Debug, Clone)]
pub(crate) struct CorpusRunOptions {
    pub(crate) labels_csv: PathBuf,
    pub(crate) clips_dir: PathBuf,
    /// Verified clip → speaker mapping (`clipId,speakerId`, clip ids as `Show:EpId:ClipId`).
    pub(crate) speakers_csv: Option<PathBuf>,
    pub(crate) vote_threshold: u8,
    pub(crate) limit: Option<usize>,
    pub(crate) detector_revision: Option<DetectorRevision>,
    /// Candidate to compare with the existing detector on `comparison_partition`.
    pub(crate) candidate: Option<Candidate>,
    pub(crate) comparison_partition: ComparisonPartition,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct CorpusRunReport {
    pub(crate) schema_version: u32,
    pub(crate) corpus: CorpusIdentity,
    pub(crate) configuration: RunConfiguration,
    pub(crate) counts: CorpusCounts,
    /// Reference positives and detector predictions per kind over the scored clips.
    pub(crate) prevalence: BTreeMap<String, KindPrevalence>,
    pub(crate) partition: PartitionSummary,
    /// Metrics over every scored clip. The detector is not trained on this corpus.
    pub(crate) all_scored: Option<BenchmarkReport>,
    /// Metrics over the speaker-exclusive held-out partition, when a verified mapping exists.
    pub(crate) held_out: Option<BenchmarkReport>,
    /// Bootstrap 95% intervals for `all_scored` and `held_out`.
    pub(crate) all_scored_intervals: Option<MetricIntervals>,
    pub(crate) held_out_intervals: Option<MetricIntervals>,
    /// Robustness challenge set: clips excluded only for poor audio, difficult speech or music.
    /// Reported apart from the main results and never used to choose between candidates.
    pub(crate) challenge: Option<BenchmarkReport>,
    /// Which clips `error_review` samples: "train" when a held-out partition exists, otherwise
    /// "allScored" (and then no result is a protected held-out estimate).
    pub(crate) error_review_scope: &'static str,
    /// Deterministic sample of misclassified clip ids per kind, for manual review (no media).
    pub(crate) error_review: BTreeMap<String, ErrorSample>,
    /// Paired comparison with a candidate detector, when one was requested.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) candidate: Option<CandidateComparison>,
    pub(crate) missing_clip_ids: Vec<String>,
    pub(crate) unreadable_clip_ids: Vec<String>,
    pub(crate) limitations: Vec<&'static str>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ErrorSample {
    pub(crate) false_positives: Vec<String>,
    pub(crate) false_negatives: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct CorpusIdentity {
    pub(crate) name: &'static str,
    pub(crate) labels_sha256: String,
    pub(crate) label_rows: usize,
    pub(crate) speaker_mapping_sha256: Option<String>,
    /// SHA-256 over the sorted (clip id, WAV file SHA-256) pairs of every scored clip.
    pub(crate) scored_audio_sha256: Option<String>,
    /// The same over the scored robustness challenge clips.
    pub(crate) challenge_audio_sha256: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct RunConfiguration {
    pub(crate) detector: &'static str,
    /// Code that produced the predictions; supplied by the caller (git and source-pin state).
    pub(crate) detector_revision: Option<DetectorRevision>,
    pub(crate) detector_input: &'static str,
    pub(crate) vote_threshold: u8,
    pub(crate) limit: Option<usize>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct CorpusCounts {
    /// Rows in the label file.
    pub(crate) rows: usize,
    /// Rows read in this run (fewer than `rows` under `--limit`); the counts below add up to it.
    pub(crate) processed_rows: usize,
    /// Rows excluded by at least one flag or for lacking an affirmative label.
    pub(crate) excluded_rows: usize,
    /// Per reason; a row with several flags counts under each, so these may exceed excluded_rows.
    pub(crate) excluded: BTreeMap<&'static str, usize>,
    pub(crate) missing_audio: usize,
    pub(crate) unreadable_audio: usize,
    pub(crate) scored: usize,
    pub(crate) fluent_scored: usize,
    /// Excluded rows flagged only for audio or understandability (the robustness challenge set).
    pub(crate) challenge_rows: usize,
    /// Challenge rows whose audio was missing or unreadable.
    pub(crate) challenge_unavailable: usize,
    pub(crate) challenge_scored: usize,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct KindPrevalence {
    pub(crate) reference: usize,
    pub(crate) predicted: usize,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(
    rename_all = "camelCase",
    rename_all_fields = "camelCase",
    tag = "kind"
)]
pub(crate) enum PartitionSummary {
    /// No verified mapping: results are not speaker-exclusive and say so.
    NotSpeakerExclusive { reason: String },
    SpeakerExclusive {
        seed: &'static str,
        evaluation_fraction: f64,
        train_clips: usize,
        evaluation_clips: usize,
        train_speakers: usize,
        evaluation_speakers: usize,
    },
}

pub(crate) fn run_sep28k_corpus(
    options: &CorpusRunOptions,
) -> Result<CorpusRunReport, BenchmarkError> {
    if options.limit == Some(0) {
        return Err(BenchmarkError::ZeroLimit);
    }
    if !options.clips_dir.is_dir() {
        return Err(BenchmarkError::ClipsDirectory(
            options.clips_dir.display().to_string(),
        ));
    }
    let labels = read_file(&options.labels_csv)?;
    let rows = parse_csv(&labels, &options.labels_csv)?;
    let speaker_file = options
        .speakers_csv
        .as_ref()
        .map(|path| read_file(path).map(|text| (path, text)))
        .transpose()?;
    let speakers = speaker_file
        .as_ref()
        .map(|(path, text)| parse_speaker_mapping(text, path))
        .transpose()?;

    let mut counts = CorpusCounts {
        rows: rows.len(),
        ..CorpusCounts::default()
    };
    let mut seen = HashSet::new();
    let mut missing = Vec::new();
    let mut unreadable = Vec::new();
    let mut clips = Vec::new();
    let mut candidate_clips = Vec::new();
    let mut audio_digests = Vec::new();
    let mut challenge_clips = Vec::new();
    let mut challenge_candidate_clips = Vec::new();
    let mut challenge_digests = Vec::new();
    // The header is checked on its own so an empty or header-only manifest cannot pass.
    let header = labels
        .lines()
        .find(|line| !line.trim().is_empty())
        .map(|line| line.split(',').map(str::trim).collect::<HashSet<_>>())
        .unwrap_or_default();
    for column in SEP28K_REQUIRED_COLUMNS.into_iter().chain(["Start", "Stop"]) {
        if !header.contains(column) {
            return Err(BenchmarkError::MissingColumn(column));
        }
    }
    if rows.is_empty() {
        return Err(BenchmarkError::EmptyManifest);
    }
    for row in rows.iter().take(options.limit.unwrap_or(usize::MAX)) {
        counts.processed_rows += 1;
        validate_sep28k_votes(row)?;
        let mut entry = normalize_sep28k_row(row, options.vote_threshold, None)?;
        // Every row is validated, including rows excluded or missing audio below.
        let (Some(start), Some(stop)) = (entry.start_sample, entry.stop_sample) else {
            return Err(BenchmarkError::InvalidBounds(entry.id));
        };
        if stop <= start {
            return Err(BenchmarkError::InvalidBounds(entry.id));
        }
        if !seen.insert(entry.id.clone()) {
            return Err(BenchmarkError::DuplicateClip(entry.id));
        }
        entry.speaker_id = speakers
            .as_ref()
            .and_then(|mapping| mapping.get(&entry.id).cloned());
        let reasons = exclusion_reasons(&entry);
        if !reasons.is_empty() {
            counts.excluded_rows += 1;
            for reason in &reasons {
                *counts.excluded.entry(reason).or_default() += 1;
            }
            // Clips excluded only for audio/understandability flags form the robustness
            // challenge set, scored apart from the main results.
            if reasons
                .iter()
                .all(|reason| CHALLENGE_REASONS.contains(reason))
            {
                counts.challenge_rows += 1;
                match score_clip(&options.clips_dir, entry, stop - start, options.candidate)? {
                    ClipOutcome::Scored(pair, digest) => {
                        let (baseline, candidate) = *pair;
                        challenge_digests.push(digest);
                        challenge_clips.push(baseline);
                        challenge_candidate_clips.push(candidate);
                    }
                    ClipOutcome::Missing(_) | ClipOutcome::Unreadable(_) => {
                        counts.challenge_unavailable += 1
                    }
                }
            }
            continue;
        }
        match score_clip(&options.clips_dir, entry, stop - start, options.candidate)? {
            ClipOutcome::Scored(pair, digest) => {
                let (baseline, candidate) = *pair;
                audio_digests.push(digest);
                clips.push(baseline);
                candidate_clips.push(candidate);
            }
            ClipOutcome::Missing(id) => {
                counts.missing_audio += 1;
                missing.push(id);
            }
            ClipOutcome::Unreadable(id) => {
                counts.unreadable_audio += 1;
                unreadable.push(id);
            }
        }
    }

    counts.scored = clips.len();
    counts.fluent_scored = clips
        .iter()
        .filter(|clip| clip.reference_kinds.is_empty())
        .count();
    let prevalence = BENCHMARK_KINDS
        .into_iter()
        .map(|kind| {
            (
                kind_name(kind).to_owned(),
                KindPrevalence {
                    reference: clips
                        .iter()
                        .filter(|clip| clip.reference_kinds.contains(&kind))
                        .count(),
                    predicted: clips
                        .iter()
                        .filter(|clip| clip.predicted_kinds.contains(&kind))
                        .count(),
                },
            )
        })
        .collect();

    let (partition, held_out) = match &speakers {
        None => (
            PartitionSummary::NotSpeakerExclusive {
                reason: "no verified speaker mapping was supplied".to_owned(),
            },
            None,
        ),
        Some(_) if clips.iter().any(|clip| clip.speaker_id.is_none()) => (
            PartitionSummary::NotSpeakerExclusive {
                reason: format!(
                    "{} scored clips have no verified speaker",
                    clips
                        .iter()
                        .filter(|clip| clip.speaker_id.is_none())
                        .count()
                ),
            },
            None,
        ),
        Some(_) if speaker_count(&clips) < 2 => (
            PartitionSummary::NotSpeakerExclusive {
                reason: "fewer than two verified speakers among the scored clips".to_owned(),
            },
            None,
        ),
        Some(_) => {
            let (train, evaluation) =
                held_out_speaker_split(&clips, DEFAULT_EVALUATION_FRACTION, PARTITION_SEED);
            let summary = PartitionSummary::SpeakerExclusive {
                seed: PARTITION_SEED,
                evaluation_fraction: DEFAULT_EVALUATION_FRACTION,
                train_clips: train.len(),
                evaluation_clips: evaluation.len(),
                train_speakers: speaker_count(&train),
                evaluation_speakers: speaker_count(&evaluation),
            };
            let held_out = (!evaluation.is_empty())
                .then(|| evaluate_clips(&evaluation))
                .transpose()?;
            (summary, held_out)
        }
    };

    counts.challenge_scored = challenge_clips.len();
    let (train_clips, held_out_clips) = match &partition {
        PartitionSummary::SpeakerExclusive { .. } => {
            held_out_speaker_split(&clips, DEFAULT_EVALUATION_FRACTION, PARTITION_SEED)
        }
        PartitionSummary::NotSpeakerExclusive { .. } => (Vec::new(), Vec::new()),
    };
    let all_scored_intervals = bootstrap_intervals(&clips)?;
    let held_out_intervals = bootstrap_intervals(&held_out_clips)?;
    // With a protected held-out partition, review only training errors: listening to held-out
    // errors during development would leak the test set.
    let (error_review_scope, error_review) = if held_out_clips.is_empty() {
        ("allScored", error_review_sample(&clips))
    } else {
        ("train", error_review_sample(&train_clips))
    };

    let labels_sha256 = sha256_hex(labels.as_bytes());
    let speaker_mapping_sha256 = speaker_file
        .as_ref()
        .map(|(_, text)| sha256_hex(text.as_bytes()));
    let scored_audio_sha256 = digest_of(&mut audio_digests);
    let candidate = match options.candidate {
        None => None,
        Some(candidate) => {
            let partition_name = options.comparison_partition;
            let (baseline_side, candidate_side) = match (&partition, partition_name) {
                (PartitionSummary::SpeakerExclusive { .. }, ComparisonPartition::Train) => (
                    held_out_speaker_split(&clips, DEFAULT_EVALUATION_FRACTION, PARTITION_SEED).0,
                    held_out_speaker_split(
                        &candidate_clips,
                        DEFAULT_EVALUATION_FRACTION,
                        PARTITION_SEED,
                    )
                    .0,
                ),
                (PartitionSummary::SpeakerExclusive { .. }, ComparisonPartition::HeldOut) => (
                    held_out_clips.clone(),
                    held_out_speaker_split(
                        &candidate_clips,
                        DEFAULT_EVALUATION_FRACTION,
                        PARTITION_SEED,
                    )
                    .1,
                ),
                (PartitionSummary::NotSpeakerExclusive { .. }, _) => {
                    return Err(BenchmarkError::NoComparisonPartition)
                }
            };
            let inputs = ComparisonInputs {
                labels_sha256: labels_sha256.clone(),
                speaker_mapping_sha256: speaker_mapping_sha256.clone(),
                scored_audio_sha256: scored_audio_sha256.clone(),
                vote_threshold: options.vote_threshold,
            };
            Some(CandidateComparison {
                candidate: candidate.name(),
                partition: partition_name,
                paired: paired_comparison((&inputs, &baseline_side), (&inputs, &candidate_side))?,
                challenge_candidate: (!challenge_candidate_clips.is_empty())
                    .then(|| evaluate_clips(&challenge_candidate_clips))
                    .transpose()?,
            })
        }
    };

    missing.sort();
    unreadable.sort();
    Ok(CorpusRunReport {
        schema_version: 1,
        corpus: CorpusIdentity {
            name: "SEP-28k",
            labels_sha256,
            label_rows: rows.len(),
            speaker_mapping_sha256,
            scored_audio_sha256,
            challenge_audio_sha256: digest_of(&mut challenge_digests),
        },
        configuration: RunConfiguration {
            detector: "existing-detector",
            detector_revision: options.detector_revision.clone(),
            detector_input: "clip audio only; no transcript",
            vote_threshold: options.vote_threshold,
            limit: options.limit,
        },
        counts,
        prevalence,
        partition,
        all_scored: (!clips.is_empty())
            .then(|| evaluate_clips(&clips))
            .transpose()?,
        held_out,
        all_scored_intervals,
        held_out_intervals,
        challenge: (!challenge_clips.is_empty())
            .then(|| evaluate_clips(&challenge_clips))
            .transpose()?,
        error_review_scope,
        error_review,
        candidate,
        missing_clip_ids: missing.into_iter().take(LISTED_ID_LIMIT).collect(),
        unreadable_clip_ids: unreadable.into_iter().take(LISTED_ID_LIMIT).collect(),
        limitations: vec![
            "SEP-28k labels are clip-level votes by non-clinician annotators, not a clinical reference.",
            "Clip classification only; no event timing is evaluated.",
            "The detector receives clip audio without a transcript, so transcript-based detections cannot fire.",
            "Precision, recall and F1 are 0 when their denominator is 0; check prevalence before reading them.",
            "Intervals are percentile bootstrap intervals over speakers (or clips without a complete verified mapping); they do not cover label noise.",
        ],
    })
}

/// Up to `ERROR_SAMPLE_PER_KIND` false-positive and false-negative clip ids per kind, chosen by a
/// seeded hash so the sample is stable and not biased towards file order.
pub(crate) fn error_review_sample(clips: &[BenchmarkClip]) -> BTreeMap<String, ErrorSample> {
    BENCHMARK_KINDS
        .into_iter()
        .map(|kind| {
            let pick = |predicate: &dyn Fn(&BenchmarkClip) -> bool| {
                let mut ids = clips
                    .iter()
                    .filter(|clip| predicate(clip))
                    .map(|clip| clip.id.clone())
                    .collect::<Vec<_>>();
                ids.sort_by_key(|id| {
                    (
                        stable_hash(&format!("{ERROR_SAMPLE_SEED}:{id}")),
                        id.clone(),
                    )
                });
                ids.truncate(ERROR_SAMPLE_PER_KIND);
                ids
            };
            (
                kind_name(kind).to_owned(),
                ErrorSample {
                    false_positives: pick(&|clip| {
                        clip.predicted_kinds.contains(&kind)
                            && !clip.reference_kinds.contains(&kind)
                    }),
                    false_negatives: pick(&|clip| {
                        clip.reference_kinds.contains(&kind)
                            && !clip.predicted_kinds.contains(&kind)
                    }),
                },
            )
        })
        .collect()
}

pub(crate) fn digest_of(lines: &mut [String]) -> Option<String> {
    (!lines.is_empty()).then(|| {
        lines.sort();
        sha256_hex(lines.join("\n").as_bytes())
    })
}

pub(crate) fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}
