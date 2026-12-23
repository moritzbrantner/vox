//! The SEP-28k corpus on disk: its label CSV, speaker mapping and clip audio.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use stutter_tracker_lib::speech_analysis::StutterKind;

use crate::error::BenchmarkError;
use crate::metrics::BENCHMARK_KINDS;

/// SEP-28k `Start`/`Stop` are sample offsets into the 16 kHz episode audio.
pub(crate) const SEP28K_SAMPLE_RATE: u32 = 16_000;

pub(crate) const SEP28K_REQUIRED_COLUMNS: [&str; 15] = [
    "Show",
    "EpId",
    "ClipId",
    "Unsure",
    "PoorAudioQuality",
    "Prolongation",
    "Block",
    "SoundRep",
    "WordRep",
    "DifficultToUnderstand",
    "Interjection",
    "NoStutteredWords",
    "NaturalPause",
    "Music",
    "NoSpeech",
];

pub(crate) const CHALLENGE_REASONS: [&str; 3] =
    ["poorAudioQuality", "difficultToUnderstand", "music"];

pub(crate) type Sep28kRow = HashMap<String, String>;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Sep28kFlags {
    pub(crate) no_stutter: bool,
    pub(crate) unsure: bool,
    pub(crate) poor_audio_quality: bool,
    pub(crate) difficult_to_understand: bool,
    pub(crate) natural_pause: bool,
    pub(crate) music: bool,
    pub(crate) no_speech: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Sep28kManifestEntry {
    pub(crate) id: String,
    pub(crate) show: String,
    pub(crate) episode_id: String,
    pub(crate) clip_id: String,
    pub(crate) start_sample: Option<u64>,
    pub(crate) stop_sample: Option<u64>,
    pub(crate) speaker_id: Option<String>,
    pub(crate) reference_kinds: Vec<StutterKind>,
    pub(crate) annotation_votes: HashMap<StutterKind, u8>,
    pub(crate) flags: Sep28kFlags,
}

pub(crate) fn normalize_sep28k_row(
    row: &Sep28kRow,
    vote_threshold: u8,
    speaker_id: Option<&str>,
) -> Result<Sep28kManifestEntry, BenchmarkError> {
    if !(1..=3).contains(&vote_threshold) {
        return Err(BenchmarkError::InvalidVoteThreshold);
    }

    let show = first(row, &["Show", "show"]).unwrap_or("unknown-show");
    let episode_id = first(row, &["EpId", "episodeId", "episode_id"]).unwrap_or("unknown-episode");
    let clip_id = first(row, &["ClipId", "clipId", "clip_id"]).unwrap_or("unknown-clip");
    let speaker_id = speaker_id.map(str::to_owned).or_else(|| {
        first(row, &["speaker", "Speaker", "speakerId", "speaker_id"]).map(str::to_owned)
    });

    let annotation_votes = BENCHMARK_KINDS
        .into_iter()
        .map(|kind| (kind, sep28k_votes(row, kind)))
        .collect::<HashMap<_, _>>();
    let reference_kinds = BENCHMARK_KINDS
        .into_iter()
        .filter(|kind| annotation_votes.get(kind).copied().unwrap_or_default() >= vote_threshold)
        .collect();

    Ok(Sep28kManifestEntry {
        id: format!("{show}:{episode_id}:{clip_id}"),
        show: show.to_owned(),
        episode_id: episode_id.to_owned(),
        clip_id: clip_id.to_owned(),
        start_sample: unsigned(row, &["Start", "start"]),
        stop_sample: unsigned(row, &["Stop", "stop"]),
        speaker_id,
        reference_kinds,
        annotation_votes,
        flags: Sep28kFlags {
            no_stutter: selected(
                row,
                &["NoStutteredWords", "NoStutter", "No Stuttered Words"],
                vote_threshold,
            ),
            unsure: selected(row, &["Unsure"], vote_threshold),
            poor_audio_quality: selected(
                row,
                &["PoorAudioQuality", "Poor Audio Quality"],
                vote_threshold,
            ),
            difficult_to_understand: selected(
                row,
                &["DifficultToUnderstand", "Difficult To Understand"],
                vote_threshold,
            ),
            natural_pause: selected(row, &["NaturalPause", "Natural Pause"], vote_threshold),
            music: selected(row, &["Music"], vote_threshold),
            no_speech: selected(row, &["NoSpeech", "No Speech"], vote_threshold),
        },
    })
}

#[cfg(test)]
pub(crate) fn should_evaluate_sep28k(entry: &Sep28kManifestEntry) -> bool {
    !(entry.flags.unsure
        || entry.flags.poor_audio_quality
        || entry.flags.difficult_to_understand
        || entry.flags.music
        || entry.flags.no_speech)
}

pub(crate) fn exclusion_reasons(entry: &Sep28kManifestEntry) -> Vec<&'static str> {
    let flags = &entry.flags;
    let mut reasons = [
        (flags.unsure, "unsure"),
        (flags.poor_audio_quality, "poorAudioQuality"),
        (flags.difficult_to_understand, "difficultToUnderstand"),
        (flags.music, "music"),
        (flags.no_speech, "noSpeech"),
    ]
    .into_iter()
    .filter_map(|(flagged, reason)| flagged.then_some(reason))
    .collect::<Vec<_>>();
    if entry.reference_kinds.is_empty() && !flags.no_stutter {
        reasons.push("noAffirmativeLabel");
    }
    reasons
}

pub(crate) fn sep28k_votes(row: &Sep28kRow, kind: StutterKind) -> u8 {
    let columns: &[&str] = match kind {
        StutterKind::WordRepetition => &["WordRep", "WordRepetition"],
        StutterKind::SoundRepetition => &["SoundRep", "SoundRepetition"],
        StutterKind::Prolongation => &["Prolongation"],
        StutterKind::Block => &["Block"],
        StutterKind::Filler => &["Interjection", "Filler"],
    };
    vote(row, columns)
}

pub(crate) fn selected(row: &Sep28kRow, columns: &[&str], threshold: u8) -> bool {
    vote(row, columns) >= threshold
}

pub(crate) fn vote(row: &Sep28kRow, columns: &[&str]) -> u8 {
    first(row, columns)
        .and_then(|value| value.parse::<u8>().ok())
        .unwrap_or_default()
}

pub(crate) fn unsigned(row: &Sep28kRow, columns: &[&str]) -> Option<u64> {
    first(row, columns).and_then(|value| value.parse::<u64>().ok())
}

pub(crate) fn first<'a>(row: &'a Sep28kRow, columns: &[&str]) -> Option<&'a str> {
    columns.iter().find_map(|column| {
        row.get(*column)
            .map(String::as_str)
            .filter(|value| !value.is_empty())
    })
}

/// Vote cells must be integers 0-3; a damaged cell must not silently become a negative.
pub(crate) fn validate_sep28k_votes(row: &Sep28kRow) -> Result<(), BenchmarkError> {
    for column in &SEP28K_REQUIRED_COLUMNS[..3] {
        if row.get(*column).is_none_or(|value| value.trim().is_empty()) {
            return Err(BenchmarkError::EmptyIdentity(column));
        }
    }
    for column in &SEP28K_REQUIRED_COLUMNS[3..] {
        let value = row.get(*column).map(String::as_str).unwrap_or_default();
        if !matches!(value.parse::<u8>(), Ok(0..=3)) {
            return Err(BenchmarkError::InvalidVote {
                clip_id: format!(
                    "{}:{}:{}",
                    first(row, &["Show"]).unwrap_or("?"),
                    first(row, &["EpId"]).unwrap_or("?"),
                    first(row, &["ClipId"]).unwrap_or("?")
                ),
                column,
                value: value.to_owned(),
            });
        }
    }
    Ok(())
}

/// Layout written by the dataset's own download script: `clips/<Show>/<EpId>/<Show>_<EpId>_<ClipId>.wav`.
pub(crate) fn sep28k_clip_path(clips_dir: &Path, entry: &Sep28kManifestEntry) -> PathBuf {
    clips_dir
        .join(&entry.show)
        .join(&entry.episode_id)
        .join(format!(
            "{}_{}_{}.wav",
            entry.show, entry.episode_id, entry.clip_id
        ))
}

pub(crate) fn read_mono_wav(path: &Path) -> Result<(Vec<f32>, u32), hound::Error> {
    let mut reader = hound::WavReader::open(path)?;
    let spec = reader.spec();
    let channels = usize::from(spec.channels.max(1));
    let interleaved = match spec.sample_format {
        hound::SampleFormat::Float => reader.samples::<f32>().collect::<Result<Vec<_>, _>>()?,
        hound::SampleFormat::Int => {
            let scale = 2_f32.powi(i32::from(spec.bits_per_sample) - 1);
            reader
                .samples::<i32>()
                .map(|sample| sample.map(|value| value as f32 / scale))
                .collect::<Result<Vec<_>, _>>()?
        }
    };
    let mono = interleaved
        .chunks(channels)
        .map(|frame| frame.iter().sum::<f32>() / frame.len() as f32)
        .collect();
    Ok((mono, spec.sample_rate))
}

/// Minimal CSV reader for the dataset's plain comma-separated files; quoted fields are rejected
/// rather than misparsed.
pub(crate) fn parse_csv(text: &str, path: &Path) -> Result<Vec<Sep28kRow>, BenchmarkError> {
    let mut lines = text
        .lines()
        .enumerate()
        .filter(|(_, line)| !line.trim().is_empty());
    let Some((_, header)) = lines.next() else {
        return Ok(Vec::new());
    };
    let columns = header
        .split(',')
        .map(|column| column.trim().to_owned())
        .collect::<Vec<_>>();
    // A repeated header would let one cell silently overwrite another in the row map.
    let mut seen_columns = HashSet::new();
    if let Some(duplicate) = columns
        .iter()
        .find(|column| !seen_columns.insert(column.as_str()))
    {
        return Err(BenchmarkError::Csv {
            path: path.display().to_string(),
            line: 1,
            message: format!("duplicate column `{duplicate}`"),
        });
    }
    lines
        .map(|(index, line)| {
            let error = |message: &str| BenchmarkError::Csv {
                path: path.display().to_string(),
                line: index + 1,
                message: message.to_owned(),
            };
            if line.contains('"') {
                return Err(error("quoted fields are not supported"));
            }
            let values = line.split(',').map(str::trim).collect::<Vec<_>>();
            if values.len() != columns.len() {
                return Err(error("field count does not match the header"));
            }
            Ok(columns
                .iter()
                .cloned()
                .zip(values.into_iter().map(str::to_owned))
                .collect())
        })
        .collect()
}

pub(crate) fn parse_speaker_mapping(
    text: &str,
    path: &Path,
) -> Result<HashMap<String, String>, BenchmarkError> {
    let mut mapping = HashMap::new();
    for row in parse_csv(text, path)? {
        let clip = first(&row, &["clipId", "clip_id"]);
        let speaker = first(&row, &["speakerId", "speaker_id"]);
        let (Some(clip), Some(speaker)) = (clip, speaker) else {
            continue;
        };
        if mapping
            .insert(clip.to_owned(), speaker.to_owned())
            .is_some()
        {
            return Err(BenchmarkError::DuplicateSpeakerMapping(clip.to_owned()));
        }
    }
    Ok(mapping)
}

pub(crate) fn read_file(path: &Path) -> Result<String, BenchmarkError> {
    std::fs::read_to_string(path).map_err(|error| BenchmarkError::Io {
        path: path.display().to_string(),
        message: error.to_string(),
    })
}
