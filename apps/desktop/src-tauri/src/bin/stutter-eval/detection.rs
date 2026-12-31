//! Runs the product detector and a candidate on a clip.

use std::collections::HashSet;
use std::path::Path;

use stutter_tracker_lib::speech_analysis::{
    AnalysisReport, AnalyzeSpeechRequest, Detector, EvidencePolicy, ProlongationRule,
    SpeechAnalysisError, StutterKind, PRODUCT_DETECTOR,
};
use stutter_tracker_lib::speech_pipeline::analyze_speech_session_with;

use crate::corpus_run::sha256_hex;
use crate::error::BenchmarkError;
#[cfg(test)]
use crate::metrics::{evaluate_clips, BenchmarkReport};
use crate::metrics::{BenchmarkClip, BENCHMARK_KINDS};
use crate::sep28k::{read_mono_wav, sep28k_clip_path, Sep28kManifestEntry, SEP28K_SAMPLE_RATE};

/// Allowed relative difference between decoded and labelled clip duration.
pub(crate) const DURATION_TOLERANCE: f64 = 0.05;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Candidate {
    /// Audio-only sound repetitions are withheld as insufficient evidence (#27).
    WithholdAudioOnlySoundRepetitions,
    /// Audio prolongations as spectrally stationary stretches
    /// (`ProlongationRule::SpectralStationarity`) instead of long speech-activity intervals;
    /// the baseline is the product detector with `ProlongationRule::SpeechInterval` (#27).
    SpectralStationarityProlongations,
    /// Audio-only blocks are withheld as insufficient evidence too; the baseline withholds only
    /// audio-only sound repetitions (#27).
    WithholdAudioOnlyBlocks,
}

impl Candidate {
    pub(crate) fn parse(value: &str) -> Option<Self> {
        match value {
            "withhold-audio-only-sound-repetitions" => {
                Some(Self::WithholdAudioOnlySoundRepetitions)
            }
            "spectral-stationarity-prolongations" => Some(Self::SpectralStationarityProlongations),
            "withhold-audio-only-blocks" => Some(Self::WithholdAudioOnlyBlocks),
            _ => None,
        }
    }

    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::WithholdAudioOnlySoundRepetitions => "withholdAudioOnlySoundRepetitions",
            Self::SpectralStationarityProlongations => "spectralStationarityProlongations",
            Self::WithholdAudioOnlyBlocks => "withholdAudioOnlyBlocks",
        }
    }
}

#[cfg(test)]
#[derive(Debug, Clone)]
pub(crate) struct BaselineCase {
    pub(crate) id: String,
    pub(crate) speaker_id: Option<String>,
    pub(crate) reference_kinds: Vec<StutterKind>,
    pub(crate) request: AnalyzeSpeechRequest,
}

#[cfg(test)]
pub(crate) fn evaluate_existing_detector(
    cases: &[BaselineCase],
) -> Result<BenchmarkReport, BenchmarkError> {
    let mut clips = Vec::with_capacity(cases.len());
    for case in cases {
        let report = analyze_speech_session_with(case.request.clone(), PRODUCT_DETECTOR)
            .map_err(|error| BenchmarkError::Detector(error.to_string()))?;
        clips.push(BenchmarkClip {
            id: case.id.clone(),
            speaker_id: case.speaker_id.clone(),
            duration_seconds: report.total_duration_seconds.max(0.001),
            reference_kinds: case.reference_kinds.clone(),
            predicted_kinds: DetectorOutputs::of(
                &report,
                EvidencePolicy::REPORT_ALL,
                EvidencePolicy::REPORT_ALL,
            )
            .baseline_predicted,
            abstained_kinds: Vec::new(),
            predicted_probabilities: None,
        });
    }
    evaluate_clips(&clips)
}

/// Both detectors' clip-level outputs. A detector predicts the kinds it reports as events and
/// abstains on the kinds it only withholds as insufficient evidence.
pub(crate) struct DetectorOutputs {
    pub(crate) baseline_predicted: Vec<StutterKind>,
    pub(crate) baseline_abstained: Vec<StutterKind>,
    pub(crate) candidate_predicted: Vec<StutterKind>,
    pub(crate) candidate_abstained: Vec<StutterKind>,
}

impl DetectorOutputs {
    /// Two evidence policies from one product analysis. Withholding only partitions the fused
    /// events, so a policy that withholds a subset of the product's kinds predicts the reported
    /// kinds plus the withheld kinds it does not withhold, and abstains on the rest.
    pub(crate) fn of(
        report: &AnalysisReport,
        baseline: EvidencePolicy,
        candidate: EvidencePolicy,
    ) -> Self {
        let side = |policy: EvidencePolicy| {
            let predicted = report
                .events
                .iter()
                .chain(
                    report
                        .insufficient_evidence
                        .iter()
                        .map(|possible| &possible.candidate),
                )
                .filter(|event| !policy.withholds(event))
                .map(|event| event.kind)
                .collect::<HashSet<_>>();
            let abstained = report
                .insufficient_evidence
                .iter()
                .map(|possible| possible.candidate.kind)
                .filter(|kind| !predicted.contains(kind))
                .collect::<HashSet<_>>();
            (benchmark_kinds(&predicted), benchmark_kinds(&abstained))
        };
        let (baseline_predicted, baseline_abstained) = side(baseline);
        let (candidate_predicted, candidate_abstained) = side(candidate);
        Self {
            baseline_predicted,
            baseline_abstained,
            candidate_predicted,
            candidate_abstained,
        }
    }

    /// Two analyses of the same clip under different detector configurations.
    pub(crate) fn of_two(baseline: &AnalysisReport, candidate: &AnalysisReport) -> Self {
        let (baseline_reported, baseline_withheld) = reported_and_withheld(baseline);
        let (candidate_reported, candidate_withheld) = reported_and_withheld(candidate);
        Self {
            baseline_predicted: benchmark_kinds(&baseline_reported),
            baseline_abstained: benchmark_kinds(&baseline_withheld),
            candidate_predicted: benchmark_kinds(&candidate_reported),
            candidate_abstained: benchmark_kinds(&candidate_withheld),
        }
    }
}

/// The kinds a report predicts and the kinds it abstains on.
pub(crate) fn reported_and_withheld(
    report: &AnalysisReport,
) -> (HashSet<StutterKind>, HashSet<StutterKind>) {
    let reported = report
        .events
        .iter()
        .map(|event| event.kind)
        .collect::<HashSet<_>>();
    let withheld = report
        .insufficient_evidence
        .iter()
        .map(|possible| possible.candidate.kind)
        .filter(|kind| !reported.contains(kind))
        .collect::<HashSet<_>>();
    (reported, withheld)
}

pub(crate) fn benchmark_kinds(set: &HashSet<StutterKind>) -> Vec<StutterKind> {
    BENCHMARK_KINDS
        .into_iter()
        .filter(|kind| set.contains(kind))
        .collect()
}

pub(crate) enum ClipOutcome {
    /// The clip scored by the existing detector and by the candidate, and its
    /// `clipId\tsha256(wav)` digest line.
    Scored(Box<(BenchmarkClip, BenchmarkClip)>, String),
    Missing(String),
    Unreadable(String),
}

/// Reads one clip, checks it covers its labelled interval and runs the detector on it.
pub(crate) fn score_clip(
    clips_dir: &Path,
    entry: Sep28kManifestEntry,
    labelled_samples: u64,
    candidate: Option<Candidate>,
) -> Result<ClipOutcome, BenchmarkError> {
    let path = sep28k_clip_path(clips_dir, &entry);
    if !path.is_file() {
        return Ok(ClipOutcome::Missing(entry.id));
    }
    // Clips must cover the labelled interval; a truncated extraction would be scored against
    // labels for audio it does not contain.
    let expected_seconds = labelled_samples as f64 / f64::from(SEP28K_SAMPLE_RATE);
    let Ok((samples, sample_rate)) = read_mono_wav(&path) else {
        return Ok(ClipOutcome::Unreadable(entry.id));
    };
    if samples.is_empty() {
        return Ok(ClipOutcome::Unreadable(entry.id));
    }
    let duration_seconds = samples.len() as f64 / f64::from(sample_rate);
    if (duration_seconds - expected_seconds).abs() > expected_seconds * DURATION_TOLERANCE {
        return Ok(ClipOutcome::Unreadable(entry.id));
    }
    let request = AnalyzeSpeechRequest {
        segments: Vec::new(),
        pauses: Vec::new(),
        session_started_at: None,
        samples: Some(samples),
        sample_rate: Some(sample_rate),
        audio_start_seconds: 0.0,
    };
    let analyze = |detector: Detector| {
        match analyze_speech_session_with(request.clone(), detector) {
            Ok(report) => Ok(Some(report)),
            // Input validation (too short, non-finite samples): this clip is unusable, not the run.
            Err(SpeechAnalysisError::Invalid(_)) => Ok(None),
            Err(error) => Err(BenchmarkError::Detector(error.to_string())),
        }
    };
    let outputs = match candidate {
        Some(Candidate::SpectralStationarityProlongations) => {
            let (Some(baseline), Some(candidate)) = (
                analyze(Detector {
                    prolongation: ProlongationRule::SpeechInterval,
                    ..PRODUCT_DETECTOR
                })?,
                analyze(PRODUCT_DETECTOR)?,
            ) else {
                return Ok(ClipOutcome::Unreadable(entry.id));
            };
            DetectorOutputs::of_two(&baseline, &candidate)
        }
        Some(Candidate::WithholdAudioOnlySoundRepetitions) => {
            let Some(report) = analyze(PRODUCT_DETECTOR)? else {
                return Ok(ClipOutcome::Unreadable(entry.id));
            };
            DetectorOutputs::of(
                &report,
                EvidencePolicy::REPORT_ALL,
                EvidencePolicy::WITHHOLD_SOUND_REPETITIONS,
            )
        }
        Some(Candidate::WithholdAudioOnlyBlocks) => {
            let Some(report) = analyze(PRODUCT_DETECTOR)? else {
                return Ok(ClipOutcome::Unreadable(entry.id));
            };
            DetectorOutputs::of(
                &report,
                EvidencePolicy::WITHHOLD_SOUND_REPETITIONS,
                EvidencePolicy::WITHHOLD_SOUND_REPETITIONS_AND_BLOCKS,
            )
        }
        // Without a candidate both sides are the product detector.
        None => {
            let Some(report) = analyze(PRODUCT_DETECTOR)? else {
                return Ok(ClipOutcome::Unreadable(entry.id));
            };
            DetectorOutputs::of(
                &report,
                PRODUCT_DETECTOR.evidence,
                PRODUCT_DETECTOR.evidence,
            )
        }
    };
    let digest = format!(
        "{}\t{}",
        entry.id,
        sha256_hex(&std::fs::read(&path).map_err(|error| BenchmarkError::Io {
            path: path.display().to_string(),
            message: error.to_string(),
        })?)
    );
    let baseline = BenchmarkClip {
        id: entry.id,
        speaker_id: entry.speaker_id,
        duration_seconds,
        reference_kinds: entry.reference_kinds,
        predicted_kinds: outputs.baseline_predicted,
        abstained_kinds: outputs.baseline_abstained,
        predicted_probabilities: None,
    };
    let candidate = BenchmarkClip {
        predicted_kinds: outputs.candidate_predicted,
        abstained_kinds: outputs.candidate_abstained,
        ..baseline.clone()
    };
    Ok(ClipOutcome::Scored(Box::new((baseline, candidate)), digest))
}
