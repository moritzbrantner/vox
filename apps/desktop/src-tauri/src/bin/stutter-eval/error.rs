//! Why a benchmark run was refused.

use stutter_tracker_lib::speech_analysis::StutterKind;

#[derive(Debug, thiserror::Error)]
pub(crate) enum BenchmarkError {
    #[error("vote threshold must be between 1 and 3")]
    InvalidVoteThreshold,
    #[cfg(test)]
    #[error("evaluation fraction must be between 0 and 1")]
    InvalidEvaluationFraction,
    #[error("benchmark clip `{0}` has an invalid duration")]
    InvalidDuration(String),
    #[cfg(test)]
    #[error("speaker-safe splitting requires explicit speaker metadata for every clip")]
    MissingSpeaker,
    #[error("clip `{clip_id}` is missing a complete probability vector")]
    IncompleteProbabilityVector { clip_id: String },
    #[error("probability for {kind:?} in clip `{clip_id}` must be between 0 and 1")]
    InvalidProbability { clip_id: String, kind: StutterKind },
    #[error("existing detector baseline failed: {0}")]
    Detector(String),
    #[error("cannot read {path}: {message}")]
    Io { path: String, message: String },
    #[error("{path}:{line}: {message}")]
    Csv {
        path: String,
        line: usize,
        message: String,
    },
    #[error("corpus manifest lists clip `{0}` more than once")]
    DuplicateClip(String),
    #[error("speaker mapping lists clip `{0}` more than once")]
    DuplicateSpeakerMapping(String),
    #[error(
        "a candidate comparison needs a speaker-exclusive partition (a verified speaker mapping)"
    )]
    NoComparisonPartition,
    #[error("runs are not comparable: {0} differs")]
    IncomparableRuns(&'static str),
    #[error("labels contain no clip rows")]
    EmptyManifest,
    #[error("the row limit must be at least 1")]
    ZeroLimit,
    #[error("clips directory {0} does not exist or is not a directory")]
    ClipsDirectory(String),
    #[error("a label row has an empty {0}")]
    EmptyIdentity(&'static str),
    #[error("clip `{0}` needs numeric Start/Stop sample offsets with Stop > Start")]
    InvalidBounds(String),
    #[error("labels are missing required SEP-28k column `{0}`")]
    MissingColumn(&'static str),
    #[error("clip `{clip_id}` has invalid {column} value `{value}` (expected 0-3)")]
    InvalidVote {
        clip_id: String,
        column: &'static str,
        value: String,
    },
}
