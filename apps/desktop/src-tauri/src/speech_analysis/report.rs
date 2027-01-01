//! What an analysis takes in and reports: the wire format the web view and saved sessions use.

use std::collections::HashMap;

use audio_analysis_core::CaptureMetrics;
use serde::{Deserialize, Serialize};

use crate::speech_pipeline::AnalysisCapabilities;

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AnalyzeSpeechRequest {
    pub segments: Vec<TranscriptSegmentInput>,
    pub pauses: Vec<PauseInput>,
    pub session_started_at: Option<String>,
    pub samples: Option<Vec<f32>>,
    pub sample_rate: Option<u32>,
    /// Session time of the first sample. Long captures send only their end, and the transcript
    /// and pauses are timed from the start of the session. Absent means 0.
    #[serde(default)]
    pub audio_start_seconds: f64,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TranscriptSegmentInput {
    pub text: String,
    pub start_seconds: f64,
    pub end_seconds: f64,
    pub confidence: Option<f32>,
    pub speaker_score: Option<f32>,
    pub is_final: bool,
    /// `Some(Unaligned)` when the recognizer gave no usable timing: the times only order the
    /// segment, so no prolongation timing is derived from it (vox#26).
    #[serde(default)]
    pub alignment: Option<SegmentAlignment>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum SegmentAlignment {
    Unaligned,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PauseInput {
    pub start_seconds: f64,
    pub end_seconds: f64,
    pub after_text: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AnalysisReport {
    /// Identifies this detector's behaviour in saved analysis provenance.
    pub analyzer_version: &'static str,
    pub session_started_at: Option<String>,
    pub total_duration_seconds: f64,
    pub word_count: usize,
    pub stutter_count: usize,
    pub stutters_per_minute: f64,
    pub severity: Severity,
    pub speech_stats: SpeechStats,
    pub blocker_stats: BlockerStats,
    pub chunks: Vec<ChunkAnalysis>,
    pub events: Vec<StutterEvent>,
    pub by_kind: HashMap<StutterKind, usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub acoustic_stats: Option<AcousticStats>,
    /// Generic capture observations (audio-analysis) of the audio window this report analyzed, at
    /// the request's sample rate. The product quality gate interprets them; absent without audio.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub capture_metrics: Option<CaptureMetrics>,
    /// Typed observations that interpreted events cite, plus explicit missing observations.
    /// Absent from the batch reference (`analyze_speech_session_impl`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub observations: Option<Vec<crate::speech_pipeline::Observation>>,
    /// Which outputs this analyzer produces, so a reduced analyzer is never read as a richer
    /// one. Absent from the batch reference and older reports.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub capabilities: Option<AnalysisCapabilities>,
    /// Detections withheld for insufficient evidence: not events, and left out of every count,
    /// rate and trend. Each keeps the candidate it was withheld from, with its evidence.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub insufficient_evidence: Vec<PossibleEvent>,
}

/// A "possible – not enough evidence" detection (`AnalysisReport::insufficient_evidence`).
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PossibleEvent {
    pub reason: InsufficientEvidenceReason,
    /// The withheld candidate, with its evidence (cited observations are in the report).
    pub candidate: StutterEvent,
}

#[derive(Debug, Clone, Copy, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum InsufficientEvidenceReason {
    /// Only the audio supports it; no transcript evidence was available or overlapping.
    AudioOnly,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SpeechStats {
    pub speaking_duration_seconds: f64,
    pub pause_duration_seconds: f64,
    pub words_per_minute: f64,
    pub articulation_rate_wpm: f64,
    pub mean_chunk_words: f64,
    pub mean_chunk_duration_seconds: f64,
    pub event_density_per_100_words: f64,
    pub fluency_percentage: f64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BlockerStats {
    pub block_count: usize,
    pub total_block_seconds: f64,
    pub average_block_seconds: f64,
    pub longest_block_seconds: f64,
    pub blocks_per_minute: f64,
    pub blocked_time_percentage: f64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AcousticStats {
    pub analyzed_duration_seconds: f64,
    pub speech_duration_seconds: f64,
    pub silence_duration_seconds: f64,
    pub voice_activity_ratio: f64,
    pub onset_count: usize,
    pub mean_onset_rate: f64,
    pub mean_rms: f64,
    pub noise_floor_rms: f64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ChunkAnalysis {
    pub index: usize,
    pub start_seconds: f64,
    pub end_seconds: f64,
    pub duration_seconds: f64,
    pub text: String,
    pub word_count: usize,
    pub stutter_count: usize,
    pub block_count: usize,
    pub filler_count: usize,
    pub words_per_minute: f64,
    pub silent_pause_seconds: f64,
    pub average_confidence: Option<f32>,
}

#[derive(Debug, Clone, Copy, Eq, Hash, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum StutterKind {
    WordRepetition,
    SoundRepetition,
    Prolongation,
    Block,
    Filler,
}

#[derive(Debug, Clone, Copy, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum Severity {
    None,
    Mild,
    Moderate,
    High,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StutterEvent {
    pub kind: StutterKind,
    pub start_seconds: f64,
    pub end_seconds: f64,
    pub text: String,
    pub detail: String,
    pub confidence: f32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source: Option<EventSource>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub acoustic_evidence: Option<AcousticEvidence>,
    /// Stable id, supporting observations and decision of an event interpreted from typed
    /// observations (`speech_pipeline`); absent for events of stages not yet on that path.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub evidence: Option<EventEvidence>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EventEvidence {
    pub id: String,
    /// Ids of the observations (in `AnalysisReport::observations`) the decision rests on.
    pub supporting: Vec<String>,
    /// Ids of observations that speak against the decision without overturning it (e.g. speech
    /// activity inside a transcript pause reported as a block). Empty when none were observed;
    /// a missing channel is never a conflict or a confirmation.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub conflicting: Vec<String>,
    pub explanation: String,
}

impl EventEvidence {
    pub(super) fn new(id: String, supporting: Vec<String>, explanation: String) -> Self {
        Self {
            id,
            supporting,
            conflicting: Vec::new(),
            explanation,
        }
    }
}

#[derive(Debug, Clone, Copy, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum EventSource {
    Transcript,
    Acoustic,
    Fused,
}

#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AcousticEvidence {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub energy_rms: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub silence_seconds: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub onset_count: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub onset_rate: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pitch_mean_hz: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pitch_stability: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub spectral_centroid_hz: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub zero_crossing_rate: Option<f64>,
}
