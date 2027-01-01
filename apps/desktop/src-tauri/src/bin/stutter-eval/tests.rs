use std::collections::{HashMap, HashSet};
use std::path::PathBuf;

use stutter_tracker_lib::speech_analysis::{
    AnalyzeSpeechRequest, EvidencePolicy, StutterKind, TranscriptSegmentInput, PRODUCT_DETECTOR,
};
use stutter_tracker_lib::speech_pipeline::analyze_speech_session_with;

use crate::bootstrap::{bootstrap_intervals, percentile_interval, Interval, BOOTSTRAP_RESAMPLES};
use crate::comparison::{paired_comparison, ComparisonInputs, ComparisonPartition};
use crate::corpus_run::{
    error_review_sample, run_sep28k_corpus, CorpusRunOptions, PartitionSummary,
};
use crate::detection::{evaluate_existing_detector, BaselineCase, Candidate, DetectorOutputs};
use crate::error::BenchmarkError;
use crate::metrics::{evaluate_clips, BenchmarkClip, BENCHMARK_KINDS};
use crate::partition::{
    held_out_speaker_split, speaker_count, speaker_safe_split, DEFAULT_EVALUATION_FRACTION,
    PARTITION_SEED,
};
use crate::revision::{DetectorRevision, SourceCheckout};
use crate::sep28k::{normalize_sep28k_row, should_evaluate_sep28k, Sep28kRow};

fn row(entries: &[(&str, &str)]) -> Sep28kRow {
    entries
        .iter()
        .map(|(key, value)| ((*key).to_owned(), (*value).to_owned()))
        .collect()
}

fn clip(
    id: &str,
    speaker_id: Option<&str>,
    reference_kinds: Vec<StutterKind>,
    predicted_kinds: Vec<StutterKind>,
) -> BenchmarkClip {
    BenchmarkClip {
        id: id.to_owned(),
        speaker_id: speaker_id.map(str::to_owned),
        duration_seconds: 3.0,
        reference_kinds,
        predicted_kinds,
        abstained_kinds: Vec::new(),
        predicted_probabilities: None,
    }
}

fn complete_probabilities(default: f64) -> HashMap<StutterKind, f64> {
    BENCHMARK_KINDS
        .into_iter()
        .map(|kind| (kind, default))
        .collect()
}

#[test]
fn sep28k_normalization_uses_the_product_taxonomy_and_real_no_stutter_column() {
    let input = row(&[
        ("Show", "HeStutters"),
        ("EpId", "7"),
        ("ClipId", "12"),
        ("Start", "48000"),
        ("Stop", "192000"),
        ("WordRep", "2"),
        ("SoundRep", "1"),
        ("Prolongation", "3"),
        ("Block", "0"),
        ("Interjection", "2"),
        ("NoStutteredWords", "2"),
    ]);

    let entry = normalize_sep28k_row(&input, 2, Some("speaker-17")).unwrap();
    assert_eq!(entry.id, "HeStutters:7:12");
    assert_eq!(entry.show, "HeStutters");
    assert_eq!(entry.episode_id, "7");
    assert_eq!(entry.clip_id, "12");
    assert_eq!(entry.start_sample, Some(48_000));
    assert_eq!(entry.stop_sample, Some(192_000));
    assert_eq!(entry.speaker_id.as_deref(), Some("speaker-17"));
    assert_eq!(
        entry.reference_kinds,
        vec![
            StutterKind::WordRepetition,
            StutterKind::Prolongation,
            StutterKind::Filler,
        ]
    );
    assert_eq!(entry.annotation_votes[&StutterKind::SoundRepetition], 1);
    assert!(entry.flags.no_stutter);
    assert!(!entry.flags.unsure);
    assert!(!entry.flags.poor_audio_quality);
    assert!(!entry.flags.difficult_to_understand);
    assert!(!entry.flags.natural_pause);
    assert!(!entry.flags.music);
    assert!(!entry.flags.no_speech);
    assert!(should_evaluate_sep28k(&entry));
}

#[test]
fn sep28k_quality_flags_fail_closed_for_evaluation() {
    let input = row(&[
        ("Show", "show"),
        ("EpId", "1"),
        ("ClipId", "2"),
        ("PoorAudioQuality", "2"),
    ]);
    let entry = normalize_sep28k_row(&input, 2, None).unwrap();
    assert!(!should_evaluate_sep28k(&entry));
}

#[test]
fn fluent_false_positive_rate_uses_only_fluent_clips_as_the_denominator() {
    let report = evaluate_clips(&[
        clip(
            "a",
            Some("speaker-a"),
            vec![StutterKind::WordRepetition],
            vec![StutterKind::WordRepetition],
        ),
        clip(
            "b",
            Some("speaker-b"),
            vec![StutterKind::Block],
            vec![StutterKind::Filler],
        ),
        clip("c", Some("speaker-c"), vec![], vec![StutterKind::Filler]),
    ])
    .unwrap();

    assert_eq!(report.clip_count, 3);
    assert_eq!(report.speaker_count, 3);
    assert_eq!(report.false_positive_clip_rate, 1.0);
    assert_eq!(report.by_kind[&StutterKind::WordRepetition].f1, 1.0);
    assert_eq!(report.by_kind[&StutterKind::Block].false_negative, 1);
    assert_eq!(report.by_kind[&StutterKind::Filler].false_positive, 2);
    assert!(report.micro_precision < 1.0);
    assert!(report.micro_recall < 1.0);
    assert!(report.micro_f1 < 1.0);
    assert!(report.macro_f1 < 1.0);
    assert_eq!(report.brier_score, None);
}

#[test]
fn calibration_requires_a_complete_vector_for_every_scored_clip() {
    let mut incomplete = HashMap::new();
    incomplete.insert(StutterKind::WordRepetition, 0.9);
    let mut first = clip(
        "a",
        Some("speaker-a"),
        vec![StutterKind::WordRepetition],
        vec![StutterKind::WordRepetition],
    );
    first.predicted_probabilities = Some(incomplete);
    let second = clip("b", Some("speaker-b"), vec![], vec![]);

    assert!(matches!(
        evaluate_clips(&[first, second]),
        Err(BenchmarkError::IncompleteProbabilityVector { .. })
    ));
}

#[test]
fn calibration_scores_all_five_product_classes() {
    let mut probabilities = complete_probabilities(0.1);
    probabilities.insert(StutterKind::WordRepetition, 0.9);
    let mut item = clip(
        "a",
        Some("speaker-a"),
        vec![StutterKind::WordRepetition],
        vec![StutterKind::WordRepetition],
    );
    item.predicted_probabilities = Some(probabilities);

    let report = evaluate_clips(&[item]).unwrap();
    assert!(report
        .brier_score
        .is_some_and(|score| score > 0.0 && score < 0.1));
}

#[test]
fn speaker_safe_split_rejects_missing_identity_and_never_leaks_a_speaker() {
    assert!(matches!(
        speaker_safe_split(&[clip("missing", None, vec![], vec![])], 0.2, "fixture"),
        Err(BenchmarkError::MissingSpeaker)
    ));

    let clips = (0..20)
        .map(|index| {
            clip(
                &format!("clip-{index}"),
                Some(&format!("speaker-{}", index / 2)),
                vec![],
                vec![],
            )
        })
        .collect::<Vec<_>>();
    let (train, evaluation) = speaker_safe_split(&clips, 0.35, "fixture").unwrap();
    let train_speakers = train
        .iter()
        .filter_map(|item| item.speaker_id.as_deref())
        .collect::<HashSet<_>>();
    let evaluation_speakers = evaluation
        .iter()
        .filter_map(|item| item.speaker_id.as_deref())
        .collect::<HashSet<_>>();
    assert!(train_speakers.is_disjoint(&evaluation_speakers));
    assert_eq!(train.len() + evaluation.len(), clips.len());
}

#[test]
fn existing_detector_is_the_initial_benchmark_baseline() {
    let report = evaluate_existing_detector(&[BaselineCase {
        id: "baseline".to_owned(),
        speaker_id: Some("speaker-a".to_owned()),
        reference_kinds: vec![StutterKind::WordRepetition],
        request: AnalyzeSpeechRequest {
            segments: vec![TranscriptSegmentInput {
                text: "I I want to explain this clearly".to_owned(),
                start_seconds: 0.0,
                end_seconds: 2.0,
                confidence: Some(0.95),
                speaker_score: Some(0.98),
                is_final: true,
                alignment: None,
            }],
            pauses: vec![],
            session_started_at: None,
            samples: None,
            sample_rate: None,
            audio_start_seconds: 0.0,
        },
    }])
    .unwrap();

    assert_eq!(report.clip_count, 1);
    assert_eq!(report.speaker_count, 1);
    assert_eq!(report.by_kind.len(), BENCHMARK_KINDS.len());
}

// Synthetic corpus fixture: labels, a clip directory in the SEP-28k layout and generated
// audio. No real corpus media is used.
struct FixtureCorpus {
    root: PathBuf,
}

impl FixtureCorpus {
    fn new(name: &str) -> Self {
        let root = std::env::temp_dir().join(format!(
            "stutter-bench-{name}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(root.join("clips")).unwrap();
        Self { root }
    }

    fn labels(&self, rows: &[&str]) -> PathBuf {
        let header = "Show,EpId,ClipId,Start,Stop,Unsure,PoorAudioQuality,Prolongation,Block,SoundRep,WordRep,DifficultToUnderstand,Interjection,NoStutteredWords,NaturalPause,Music,NoSpeech";
        let path = self.root.join("labels.csv");
        std::fs::write(&path, format!("{header}\n{}\n", rows.join("\n"))).unwrap();
        path
    }

    fn speakers(&self, rows: &[(&str, &str)]) -> PathBuf {
        let path = self.root.join("speakers.csv");
        let body = rows
            .iter()
            .map(|(clip, speaker)| format!("{clip},{speaker}"))
            .collect::<Vec<_>>()
            .join("\n");
        std::fs::write(&path, format!("clipId,speakerId\n{body}\n")).unwrap();
        path
    }

    fn clip_path(&self, show: &str, episode: &str, clip: &str) -> PathBuf {
        let dir = self.root.join("clips").join(show).join(episode);
        std::fs::create_dir_all(&dir).unwrap();
        dir.join(format!("{show}_{episode}_{clip}.wav"))
    }

    fn wav(&self, show: &str, episode: &str, clip: &str, tone_hz: Option<f32>) {
        self.wav_samples(show, episode, clip, tone_hz, 48_000);
    }

    fn wav_samples(
        &self,
        show: &str,
        episode: &str,
        clip: &str,
        tone_hz: Option<f32>,
        samples: usize,
    ) {
        let spec = hound::WavSpec {
            channels: 1,
            sample_rate: 16_000,
            bits_per_sample: 16,
            sample_format: hound::SampleFormat::Int,
        };
        let mut writer =
            hound::WavWriter::create(self.clip_path(show, episode, clip), spec).unwrap();
        for index in 0..samples {
            let value = tone_hz.map_or(0.0, |hz| {
                0.3 * (2.0 * std::f32::consts::PI * hz * index as f32 / 16_000.0).sin()
            });
            writer.write_sample((value * 32_767.0) as i16).unwrap();
        }
        writer.finalize().unwrap();
    }

    fn options(&self, labels: PathBuf, speakers: Option<PathBuf>) -> CorpusRunOptions {
        CorpusRunOptions {
            labels_csv: labels,
            clips_dir: self.root.join("clips"),
            speakers_csv: speakers,
            vote_threshold: 2,
            limit: None,
            detector_revision: None,
            candidate: None,
            comparison_partition: ComparisonPartition::Train,
        }
    }
}

impl Drop for FixtureCorpus {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

const FLUENT: &str = "show,1,1,0,48000,0,0,0,0,0,0,0,0,3,0,0,0";
const PROLONGATION: &str = "show,1,2,0,48000,0,0,3,0,0,0,0,0,0,0,0,0";
const POOR_AUDIO: &str = "show,1,3,0,48000,0,2,0,0,0,0,0,0,0,0,0,0";
const MISSING: &str = "show,2,4,0,48000,0,0,0,2,0,0,0,0,0,0,0,0";
const CORRUPT: &str = "show,2,5,0,48000,0,0,0,0,0,0,0,0,3,0,0,0";

fn standard_fixture(name: &str) -> (FixtureCorpus, PathBuf) {
    let corpus = FixtureCorpus::new(name);
    corpus.wav("show", "1", "1", None);
    corpus.wav("show", "1", "2", Some(220.0));
    std::fs::write(corpus.clip_path("show", "2", "5"), b"not a wav file").unwrap();
    let labels = corpus.labels(&[FLUENT, PROLONGATION, POOR_AUDIO, MISSING, CORRUPT]);
    (corpus, labels)
}

#[test]
fn corpus_runner_scores_local_clips_and_accounts_for_every_row() {
    let (corpus, labels) = standard_fixture("accounting");
    let report = run_sep28k_corpus(&corpus.options(labels, None)).unwrap();

    assert_eq!(report.counts.rows, 5);
    assert_eq!(report.counts.processed_rows, 5);
    assert_eq!(report.counts.excluded_rows, 1);
    assert_eq!(report.counts.excluded.get("poorAudioQuality"), Some(&1));
    assert_eq!(report.counts.missing_audio, 1);
    assert_eq!(report.counts.unreadable_audio, 1);
    assert_eq!(report.counts.scored, 2);
    assert_eq!(report.counts.fluent_scored, 1);
    assert_eq!(report.missing_clip_ids, vec!["show:2:4".to_owned()]);
    assert_eq!(report.unreadable_clip_ids, vec!["show:2:5".to_owned()]);
    assert_eq!(report.prevalence["prolongation"].reference, 1);
    assert_eq!(report.prevalence["block"].reference, 0);
    let all = report.all_scored.as_ref().unwrap();
    assert_eq!(all.clip_count, 2);
    assert_eq!(all.by_kind.len(), BENCHMARK_KINDS.len());
    assert_eq!(report.corpus.labels_sha256.len(), 64);
    assert!(matches!(
        report.partition,
        PartitionSummary::NotSpeakerExclusive { .. }
    ));
    assert!(report.held_out.is_none());
}

#[test]
fn corpus_runner_output_is_deterministic() {
    let (corpus, labels) = standard_fixture("deterministic");
    let options = corpus.options(labels, None);
    let first = serde_json::to_string(&run_sep28k_corpus(&options).unwrap()).unwrap();
    let second = serde_json::to_string(&run_sep28k_corpus(&options).unwrap()).unwrap();
    assert_eq!(first, second);
}

#[test]
fn corpus_runner_partitions_only_with_a_complete_verified_speaker_mapping() {
    let corpus = FixtureCorpus::new("speakers");
    let mut rows = Vec::new();
    let mut mapping = Vec::new();
    for clip in 0..12 {
        corpus.wav("show", "1", &clip.to_string(), None);
        rows.push(format!("show,1,{clip},0,48000,0,0,0,0,0,0,0,0,3,0,0,0"));
        mapping.push((format!("show:1:{clip}"), format!("speaker-{}", clip / 2)));
    }
    let rows = rows.iter().map(String::as_str).collect::<Vec<_>>();
    let labels = corpus.labels(&rows);
    let pairs = mapping
        .iter()
        .map(|(clip, speaker)| (clip.as_str(), speaker.as_str()))
        .collect::<Vec<_>>();

    let complete =
        run_sep28k_corpus(&corpus.options(labels.clone(), Some(corpus.speakers(&pairs)))).unwrap();
    let PartitionSummary::SpeakerExclusive {
        train_clips,
        evaluation_clips,
        train_speakers,
        evaluation_speakers,
        ..
    } = complete.partition
    else {
        panic!("expected a speaker-exclusive partition");
    };
    assert_eq!(train_clips + evaluation_clips, 12);
    assert_eq!(train_speakers + evaluation_speakers, 6);
    assert!(complete.corpus.speaker_mapping_sha256.is_some());

    let partial =
        run_sep28k_corpus(&corpus.options(labels, Some(corpus.speakers(&pairs[1..])))).unwrap();
    assert!(matches!(
        partial.partition,
        PartitionSummary::NotSpeakerExclusive { ref reason } if reason.contains("1 scored clips")
    ));
    assert!(partial.held_out.is_none());
}

#[test]
fn corpus_runner_rejects_duplicate_clips_and_mappings() {
    let corpus = FixtureCorpus::new("duplicates");
    let labels = corpus.labels(&[FLUENT, FLUENT]);
    assert!(matches!(
        run_sep28k_corpus(&corpus.options(labels, None)),
        Err(BenchmarkError::DuplicateClip(id)) if id == "show:1:1"
    ));

    let labels = corpus.labels(&[FLUENT]);
    let speakers = corpus.speakers(&[("show:1:1", "a"), ("show:1:1", "b")]);
    assert!(matches!(
        run_sep28k_corpus(&corpus.options(labels, Some(speakers))),
        Err(BenchmarkError::DuplicateSpeakerMapping(_))
    ));
}

#[test]
fn corpus_runner_rejects_csv_it_cannot_parse_faithfully() {
    let corpus = FixtureCorpus::new("csv");
    let quoted = corpus.labels(&["\"show, with comma\",1,1,0,48000,0,0,0,0,0,0,0,0,3,0,0,0"]);
    assert!(matches!(
        run_sep28k_corpus(&corpus.options(quoted, None)),
        Err(BenchmarkError::Csv { .. })
    ));
    let short = corpus.labels(&["show,1,1"]);
    assert!(matches!(
        run_sep28k_corpus(&corpus.options(short, None)),
        Err(BenchmarkError::Csv { .. })
    ));
}

#[test]
fn corpus_runner_rejects_empty_and_header_only_manifests() {
    let corpus = FixtureCorpus::new("empty-manifest");
    let empty = corpus.root.join("empty.csv");
    std::fs::write(&empty, "").unwrap();
    assert!(matches!(
        run_sep28k_corpus(&corpus.options(empty, None)),
        Err(BenchmarkError::MissingColumn("Show"))
    ));
    assert!(matches!(
        run_sep28k_corpus(&corpus.options(corpus.labels(&[]), None)),
        Err(BenchmarkError::EmptyManifest)
    ));
}

#[test]
fn corpus_runner_reports_an_empty_scored_set_without_metrics() {
    let corpus = FixtureCorpus::new("empty");
    let labels = corpus.labels(&[MISSING]);
    let report = run_sep28k_corpus(&corpus.options(labels, None)).unwrap();
    assert_eq!(report.counts.scored, 0);
    assert!(report.all_scored.is_none());
}

#[test]
fn corpus_runner_reports_processed_rows_under_a_limit() {
    let (corpus, labels) = standard_fixture("limit");
    let mut options = corpus.options(labels, None);
    options.limit = Some(2);
    let report = run_sep28k_corpus(&options).unwrap();
    assert_eq!(report.counts.rows, 5);
    assert_eq!(report.counts.processed_rows, 2);
    assert_eq!(report.counts.scored, 2);
    options.limit = Some(0);
    assert!(matches!(
        run_sep28k_corpus(&options),
        Err(BenchmarkError::ZeroLimit)
    ));
}

#[test]
fn corpus_runner_counts_every_exclusion_flag_and_requires_an_affirmative_fluent_label() {
    let corpus = FixtureCorpus::new("flags");
    corpus.wav("show", "1", "7", None);
    let labels = corpus.labels(&[
        // Music and no speech together.
        "show,1,6,0,48000,0,0,0,0,0,0,0,0,0,0,2,3",
        // No stuttering kind at the threshold, but no affirmative fluent vote either.
        "show,1,7,0,48000,0,0,1,0,0,0,0,0,1,0,0,0",
    ]);
    let report = run_sep28k_corpus(&corpus.options(labels, None)).unwrap();

    assert_eq!(report.counts.excluded_rows, 2);
    assert_eq!(report.counts.excluded.get("music"), Some(&1));
    assert_eq!(report.counts.excluded.get("noSpeech"), Some(&1));
    assert_eq!(report.counts.excluded.get("noAffirmativeLabel"), Some(&2));
    assert_eq!(report.counts.fluent_scored, 0);
}

#[test]
fn corpus_runner_rejects_malformed_votes_and_missing_columns() {
    let corpus = FixtureCorpus::new("votes");
    for bad in ["x", "4", "-1", ""] {
        let labels = corpus.labels(&[&format!("show,1,1,0,48000,0,0,{bad},0,0,0,0,0,3,0,0,0")]);
        assert!(matches!(
            run_sep28k_corpus(&corpus.options(labels, None)),
            Err(BenchmarkError::InvalidVote {
                column: "Prolongation",
                ..
            })
        ));
    }

    let path = corpus.root.join("short-header.csv");
    std::fs::write(&path, "Show,EpId,ClipId,WordRep\nshow,1,1,0\n").unwrap();
    assert!(matches!(
        run_sep28k_corpus(&corpus.options(path, None)),
        Err(BenchmarkError::MissingColumn("Unsure"))
    ));
}

#[test]
fn corpus_runner_counts_detector_invalid_audio_without_aborting() {
    let corpus = FixtureCorpus::new("short");
    corpus.wav_samples("show", "1", "1", None, 1_000);
    corpus.wav("show", "1", "2", Some(220.0));
    let labels = corpus.labels(&[FLUENT, PROLONGATION]);
    let report = run_sep28k_corpus(&corpus.options(labels, None)).unwrap();

    assert_eq!(report.counts.unreadable_audio, 1);
    assert_eq!(report.unreadable_clip_ids, vec!["show:1:1".to_owned()]);
    assert_eq!(report.counts.scored, 1);
}

#[test]
fn corpus_runner_rejects_truncated_clips_and_records_an_audio_fingerprint() {
    let corpus = FixtureCorpus::new("truncated");
    corpus.wav_samples("show", "1", "1", None, 32_000);
    corpus.wav("show", "1", "2", Some(220.0));
    let labels = corpus.labels(&[FLUENT, PROLONGATION]);
    let options = corpus.options(labels, None);
    let report = run_sep28k_corpus(&options).unwrap();

    assert_eq!(report.unreadable_clip_ids, vec!["show:1:1".to_owned()]);
    assert_eq!(report.counts.scored, 1);
    let fingerprint = report.corpus.scored_audio_sha256.clone().unwrap();
    assert_eq!(fingerprint.len(), 64);

    corpus.wav("show", "1", "2", Some(440.0));
    let changed = run_sep28k_corpus(&options).unwrap();
    assert_ne!(changed.corpus.scored_audio_sha256.unwrap(), fingerprint);
}

#[test]
fn corpus_runner_rejects_empty_identities_and_a_missing_clips_directory() {
    let corpus = FixtureCorpus::new("identity");
    let labels = corpus.labels(&["show,,1,0,48000,0,0,0,0,0,0,0,0,3,0,0,0"]);
    assert!(matches!(
        run_sep28k_corpus(&corpus.options(labels, None)),
        Err(BenchmarkError::EmptyIdentity("EpId"))
    ));

    let mut options = corpus.options(corpus.labels(&[FLUENT]), None);
    options.clips_dir = corpus.root.join("no-such-dir");
    assert!(matches!(
        run_sep28k_corpus(&options),
        Err(BenchmarkError::ClipsDirectory(_))
    ));
}

#[test]
fn corpus_report_uses_camel_case_keys_throughout() {
    let corpus = FixtureCorpus::new("camel");
    let mut rows = Vec::new();
    let mut mapping = Vec::new();
    for clip in 0..6 {
        corpus.wav("show", "1", &clip.to_string(), None);
        rows.push(format!("show,1,{clip},0,48000,0,0,0,0,0,0,0,0,3,0,0,0"));
        mapping.push((format!("show:1:{clip}"), format!("speaker-{clip}")));
    }
    let rows = rows.iter().map(String::as_str).collect::<Vec<_>>();
    let pairs = mapping
        .iter()
        .map(|(clip, speaker)| (clip.as_str(), speaker.as_str()))
        .collect::<Vec<_>>();
    let report =
        run_sep28k_corpus(&corpus.options(corpus.labels(&rows), Some(corpus.speakers(&pairs))))
            .unwrap();
    let json = serde_json::to_string(&report).unwrap();
    assert!(json.contains("\"trainClips\""));
    assert!(report.held_out.is_some());
    assert!(!json.contains('_'), "snake_case key in {json}");
}

#[test]
fn corpus_runner_rejects_missing_or_unordered_clip_bounds() {
    let corpus = FixtureCorpus::new("bounds");
    corpus.wav("show", "1", "1", None);
    for row in [
        "show,1,1,,48000,0,0,0,0,0,0,0,0,3,0,0,0",
        "show,1,1,x,48000,0,0,0,0,0,0,0,0,3,0,0,0",
        "show,1,1,48000,48000,0,0,0,0,0,0,0,0,3,0,0,0",
    ] {
        assert!(matches!(
            run_sep28k_corpus(&corpus.options(corpus.labels(&[row]), None)),
            Err(BenchmarkError::InvalidBounds(_))
        ));
    }
}

#[test]
fn held_out_split_is_never_empty_and_never_everything() {
    for speakers in 2..12 {
        let clips = (0..speakers * 2)
            .map(|index| {
                clip(
                    &format!("clip-{index}"),
                    Some(&format!("speaker-{}", index / 2)),
                    vec![],
                    vec![],
                )
            })
            .collect::<Vec<_>>();
        let (train, evaluation) = held_out_speaker_split(&clips, 0.2, PARTITION_SEED);
        assert!(
            !train.is_empty() && !evaluation.is_empty(),
            "{speakers} speakers"
        );
        assert!(speaker_count(&train) > 0 && speaker_count(&evaluation) > 0);
        let train_speakers = train
            .iter()
            .filter_map(|item| item.speaker_id.as_deref())
            .collect::<HashSet<_>>();
        assert!(evaluation
            .iter()
            .all(|item| !train_speakers.contains(item.speaker_id.as_deref().unwrap())));
    }
}

#[test]
fn corpus_report_records_the_supplied_detector_revision() {
    let (corpus, labels) = standard_fixture("revision");
    let mut options = corpus.options(labels, None);
    options.detector_revision = Some(DetectorRevision {
        commit: "abc123".to_owned(),
        dirty: true,
        source_pins_sha256: Some("pins".to_owned()),
        source_mode: true,
        lockfile_sha256: Some("lock".to_owned()),
        capability_sources: vec![SourceCheckout {
            name: "audio-analysis".to_owned(),
            commit: "def456".to_owned(),
            dirty: false,
        }],
    });
    let json = serde_json::to_string(&run_sep28k_corpus(&options).unwrap()).unwrap();
    assert!(json.contains("\"detectorRevision\":{\"commit\":\"abc123\",\"dirty\":true"));
    assert!(json.contains("\"capabilitySources\":[{\"name\":\"audio-analysis\""));
}

#[test]
fn corpus_runner_validates_bounds_on_excluded_and_missing_rows_too() {
    let corpus = FixtureCorpus::new("bounds-skipped");
    // Excluded by a quality flag, and missing audio: both still need valid bounds.
    for row in [
        "show,1,3,x,48000,0,2,0,0,0,0,0,0,0,0,0,0",
        "show,2,4,48000,0,0,0,0,2,0,0,0,0,0,0,0,0",
    ] {
        assert!(matches!(
            run_sep28k_corpus(&corpus.options(corpus.labels(&[row]), None)),
            Err(BenchmarkError::InvalidBounds(_))
        ));
    }
}

#[test]
fn corpus_runner_rejects_duplicate_and_missing_bound_headers() {
    let corpus = FixtureCorpus::new("headers");
    let duplicate = corpus.root.join("duplicate.csv");
    std::fs::write(
        &duplicate,
        "Show,EpId,ClipId,Start,Stop,Unsure,PoorAudioQuality,Prolongation,Block,SoundRep,WordRep,WordRep,DifficultToUnderstand,Interjection,NoStutteredWords,NaturalPause,Music,NoSpeech\nshow,1,1,0,48000,0,0,0,0,0,2,0,0,0,3,0,0,0\n",
    )
    .unwrap();
    assert!(matches!(
        run_sep28k_corpus(&corpus.options(duplicate, None)),
        Err(BenchmarkError::Csv { ref message, .. }) if message.contains("WordRep")
    ));

    let no_bounds = corpus.root.join("no-bounds.csv");
    std::fs::write(
        &no_bounds,
        "Show,EpId,ClipId,Unsure,PoorAudioQuality,Prolongation,Block,SoundRep,WordRep,DifficultToUnderstand,Interjection,NoStutteredWords,NaturalPause,Music,NoSpeech\nshow,1,1,0,0,0,0,0,0,0,0,3,0,0,0\n",
    )
    .unwrap();
    assert!(matches!(
        run_sep28k_corpus(&corpus.options(no_bounds, None)),
        Err(BenchmarkError::MissingColumn("Start"))
    ));
}

#[test]
fn corpus_runner_reports_deterministic_bootstrap_intervals() {
    let (corpus, labels) = standard_fixture("bootstrap");
    let options = corpus.options(labels, None);
    let first = run_sep28k_corpus(&options).unwrap();
    let second = run_sep28k_corpus(&options).unwrap();

    let intervals = first.all_scored_intervals.clone().unwrap();
    assert_eq!(intervals.resampling_unit, "clip");
    assert_eq!(intervals.resamples, BOOTSTRAP_RESAMPLES);
    assert!(intervals.macro_f1.lower <= intervals.macro_f1.upper);
    assert_eq!(intervals.f1_by_kind.len(), BENCHMARK_KINDS.len());
    assert_eq!(first.all_scored_intervals, second.all_scored_intervals);
    assert!(first.held_out_intervals.is_none());
}

#[test]
fn bootstrap_resamples_speakers_when_every_clip_has_one() {
    let clips = (0..12)
        .map(|index| {
            clip(
                &format!("clip-{index}"),
                Some(&format!("speaker-{}", index / 3)),
                if index % 2 == 0 {
                    vec![StutterKind::Block]
                } else {
                    vec![]
                },
                vec![StutterKind::Block],
            )
        })
        .collect::<Vec<_>>();
    let intervals = bootstrap_intervals(&clips).unwrap().unwrap();
    assert_eq!(intervals.resampling_unit, "speaker");
    let fluent = intervals.false_positive_clip_rate.unwrap();
    assert!(fluent.lower <= fluent.upper);
    // No clip has a filler reference, so its F1 interval is undefined rather than zero.
    assert_eq!(intervals.f1_by_kind["filler"], None);
    assert!(bootstrap_intervals(&[]).unwrap().is_none());
    let one_speaker = clips
        .iter()
        .filter(|clip| clip.speaker_id.as_deref() == Some("speaker-0"))
        .cloned()
        .collect::<Vec<_>>();
    assert!(bootstrap_intervals(&one_speaker).unwrap().is_none());
}

#[test]
fn percentile_interval_takes_the_central_95_percent() {
    let interval = percentile_interval((0..=1000).map(f64::from).rev().collect());
    assert_eq!(interval.lower, 25.0);
    assert_eq!(interval.upper, 975.0);
}

#[test]
fn error_review_sample_lists_misclassified_clip_ids_deterministically() {
    let clips = vec![
        clip("fp", None, vec![], vec![StutterKind::Filler]),
        clip("fn", None, vec![StutterKind::Filler], vec![]),
        clip(
            "tp",
            None,
            vec![StutterKind::Filler],
            vec![StutterKind::Filler],
        ),
    ];
    let sample = error_review_sample(&clips);
    assert_eq!(sample["filler"].false_positives, vec!["fp".to_owned()]);
    assert_eq!(sample["filler"].false_negatives, vec!["fn".to_owned()]);
    assert!(sample["block"].false_positives.is_empty());
    assert_eq!(error_review_sample(&clips), sample);
}

#[test]
fn corpus_runner_scores_the_challenge_set_apart_from_main_results() {
    let corpus = FixtureCorpus::new("challenge");
    corpus.wav("show", "1", "1", None);
    corpus.wav("show", "1", "8", Some(220.0));
    let labels = corpus.labels(&[
        FLUENT,
        // Music-flagged but otherwise labelled: a challenge clip.
        "show,1,8,0,48000,0,0,3,0,0,0,0,0,0,0,2,0",
        // Unsure is not a robustness flag: excluded, not a challenge clip.
        "show,1,9,0,48000,2,0,3,0,0,0,0,0,0,0,0,0",
        // Music-flagged with missing audio.
        "show,1,10,0,48000,0,0,3,0,0,0,0,0,0,0,2,0",
    ]);
    let report = run_sep28k_corpus(&corpus.options(labels, None)).unwrap();

    assert_eq!(report.counts.scored, 1);
    assert_eq!(report.counts.challenge_rows, 2);
    assert_eq!(report.counts.challenge_scored, 1);
    assert_eq!(report.counts.challenge_unavailable, 1);
    assert_eq!(report.challenge.as_ref().unwrap().clip_count, 1);
    assert!(report.missing_clip_ids.is_empty());
}

#[test]
fn corpus_runner_hashes_challenge_audio_and_reviews_only_training_errors() {
    let corpus = FixtureCorpus::new("review-scope");
    let mut rows = Vec::new();
    let mut mapping = Vec::new();
    for clip in 0..10 {
        corpus.wav("show", "1", &clip.to_string(), Some(220.0));
        rows.push(format!("show,1,{clip},0,48000,0,0,0,0,0,0,0,0,3,0,0,0"));
        mapping.push((format!("show:1:{clip}"), format!("speaker-{clip}")));
    }
    corpus.wav("show", "1", "20", Some(220.0));
    rows.push("show,1,20,0,48000,0,0,3,0,0,0,0,0,0,0,2,0".to_owned());
    mapping.push(("show:1:20".to_owned(), "speaker-20".to_owned()));
    let rows = rows.iter().map(String::as_str).collect::<Vec<_>>();
    let pairs = mapping
        .iter()
        .map(|(clip, speaker)| (clip.as_str(), speaker.as_str()))
        .collect::<Vec<_>>();
    let options = corpus.options(corpus.labels(&rows), Some(corpus.speakers(&pairs)));
    let report = run_sep28k_corpus(&options).unwrap();

    assert!(report.corpus.challenge_audio_sha256.is_some());
    assert_eq!(report.error_review_scope, "train");
    let (_, held_out) = held_out_speaker_split(
        &(0..10)
            .map(|clip| clip_with_speaker(&format!("show:1:{clip}"), &format!("speaker-{clip}")))
            .collect::<Vec<_>>(),
        DEFAULT_EVALUATION_FRACTION,
        PARTITION_SEED,
    );
    let held_out_ids = held_out
        .iter()
        .map(|clip| clip.id.clone())
        .collect::<HashSet<_>>();
    for sample in report.error_review.values() {
        assert!(sample
            .false_positives
            .iter()
            .chain(&sample.false_negatives)
            .all(|id| !held_out_ids.contains(id)));
    }

    corpus.wav("show", "1", "20", Some(440.0));
    let changed = run_sep28k_corpus(&options).unwrap();
    assert_ne!(
        changed.corpus.challenge_audio_sha256,
        report.corpus.challenge_audio_sha256
    );
    assert_eq!(
        changed.corpus.scored_audio_sha256,
        report.corpus.scored_audio_sha256
    );
}

fn clip_with_speaker(id: &str, speaker: &str) -> BenchmarkClip {
    clip(id, Some(speaker), vec![], vec![])
}

#[test]
fn bootstrap_skips_draws_without_fluent_clips_for_the_fluent_rate() {
    // Fluent clips only for one of many speakers: many draws contain none of them.
    let mut clips = vec![clip(
        "fluent",
        Some("speaker-0"),
        vec![],
        vec![StutterKind::Filler],
    )];
    for index in 1..12 {
        clips.push(clip(
            &format!("clip-{index}"),
            Some(&format!("speaker-{index}")),
            vec![StutterKind::Block],
            vec![StutterKind::Block],
        ));
    }
    let fluent = bootstrap_intervals(&clips)
        .unwrap()
        .unwrap()
        .false_positive_clip_rate
        .unwrap();
    // The only fluent clip is a false positive, so every defined draw has rate 1.
    assert_eq!(fluent.lower, 1.0);
    assert_eq!(fluent.upper, 1.0);
}

fn inputs() -> ComparisonInputs {
    ComparisonInputs {
        labels_sha256: "labels".to_owned(),
        speaker_mapping_sha256: Some("mapping".to_owned()),
        scored_audio_sha256: Some("audio".to_owned()),
        vote_threshold: 2,
    }
}

/// Ten speakers; the candidate abstains on sound repetition wherever the baseline flagged it.
fn paired_clips() -> (Vec<BenchmarkClip>, Vec<BenchmarkClip>) {
    let mut baseline = Vec::new();
    for index in 0..40 {
        let speaker = format!("s{}", index % 10);
        let reference = match index % 4 {
            0 => vec![StutterKind::SoundRepetition],
            1 => vec![StutterKind::Block],
            _ => vec![],
        };
        let predicted = match index % 4 {
            1 => vec![StutterKind::Block],
            // Sound repetition fires on most fluent clips and on half the true ones.
            2 | 3 => vec![StutterKind::SoundRepetition],
            _ if index % 8 == 0 => vec![StutterKind::SoundRepetition],
            _ => vec![],
        };
        baseline.push(clip(
            &format!("c{index}"),
            Some(&speaker),
            reference,
            predicted,
        ));
    }
    let candidate = baseline
        .iter()
        .map(|clip| {
            let mut clip = clip.clone();
            if let Some(at) = clip
                .predicted_kinds
                .iter()
                .position(|kind| *kind == StutterKind::SoundRepetition)
            {
                clip.predicted_kinds.remove(at);
                clip.abstained_kinds.push(StutterKind::SoundRepetition);
            }
            clip
        })
        .collect();
    (baseline, candidate)
}

#[test]
fn abstentions_are_misses_never_fluent_negatives_or_false_positives() {
    let mut positive = clip("a", None, vec![StutterKind::SoundRepetition], vec![]);
    positive.abstained_kinds = vec![StutterKind::SoundRepetition];
    let mut fluent = clip("b", None, vec![], vec![]);
    fluent.abstained_kinds = vec![StutterKind::SoundRepetition];
    let report = evaluate_clips(&[positive, fluent]).unwrap();
    let sound = &report.by_kind[&StutterKind::SoundRepetition];

    assert_eq!(sound.false_negative, 1);
    assert_eq!(sound.false_positive, 0);
    assert_eq!(sound.true_negative, 0);
    assert_eq!(sound.abstained, 2);
    assert_eq!(sound.coverage, 0.0);
    assert_eq!(report.false_positive_clip_rate, 0.0);
    assert_eq!(report.by_kind[&StutterKind::Block].coverage, 1.0);
}

#[test]
fn paired_comparison_is_deterministic_and_judges_an_abstaining_candidate() {
    let (baseline, candidate) = paired_clips();
    let first = paired_comparison((&inputs(), &baseline), (&inputs(), &candidate)).unwrap();
    let second = paired_comparison((&inputs(), &baseline), (&inputs(), &candidate)).unwrap();
    assert_eq!(first, second);

    assert_eq!(first.resampling_unit, "speaker");
    assert!(first.false_positive_clip_rate.estimate < 0.0);
    let fluent = first.false_positive_clip_rate.interval.unwrap();
    assert!(fluent.upper < 0.0);
    // Unchanged kinds have an exactly zero paired difference.
    assert_eq!(
        first.f1_by_kind["block"].interval,
        Some(Interval {
            lower: 0.0,
            upper: 0.0
        })
    );
    let cost = &first.coverage_cost["soundRepetition"];
    assert_eq!(cost.candidate_recall, 0.0);
    assert!(cost.baseline_recall > 0.0);
    assert!(cost.coverage < 1.0);
    assert_eq!(first.promotion.rule, "abstention");
    assert!(first.promotion.promoted, "{:?}", first.promotion.criteria);
    assert!(first
        .promotion
        .criteria
        .iter()
        .any(|criterion| criterion.name == "coverageCostReported"));
}

#[test]
fn a_candidate_that_regresses_another_kind_is_not_promoted() {
    let (baseline, mut candidate) = paired_clips();
    for clip in &mut candidate {
        clip.predicted_kinds
            .retain(|kind| *kind != StutterKind::Block);
    }
    let comparison = paired_comparison((&inputs(), &baseline), (&inputs(), &candidate)).unwrap();
    assert!(!comparison.promotion.promoted);
    assert!(comparison.promotion.criteria.iter().any(|criterion| {
        criterion.name == "noKindRegresses"
            && !criterion.met
            && criterion.detail.starts_with("block")
    }));
}

#[test]
fn a_non_abstaining_candidate_uses_the_macro_f1_rule() {
    let (baseline, _) = paired_clips();
    let comparison = paired_comparison((&inputs(), &baseline), (&inputs(), &baseline)).unwrap();
    assert_eq!(comparison.promotion.rule, "macroF1");
    assert!(!comparison.promotion.promoted);
}

#[test]
fn comparisons_with_mismatched_corpus_identity_fail() {
    let (baseline, candidate) = paired_clips();
    type ChangeInput = fn(&mut ComparisonInputs);
    let mismatches: [(&str, ChangeInput); 4] = [
        ("the label file", |inputs| {
            inputs.labels_sha256 = "other".to_owned()
        }),
        ("the speaker mapping", |inputs| {
            inputs.speaker_mapping_sha256 = None
        }),
        ("the scored audio", |inputs| {
            inputs.scored_audio_sha256 = Some("other".to_owned())
        }),
        ("the vote threshold", |inputs| inputs.vote_threshold = 3),
    ];
    for (field, change) in mismatches {
        let mut other = inputs();
        change(&mut other);
        let error = paired_comparison((&inputs(), &baseline), (&other, &candidate)).unwrap_err();
        assert!(
            matches!(error, BenchmarkError::IncomparableRuns(name) if name == field),
            "{field}: {error}"
        );
    }
    let error =
        paired_comparison((&inputs(), &baseline), (&inputs(), &candidate[1..])).unwrap_err();
    assert!(matches!(
        error,
        BenchmarkError::IncomparableRuns("the scored clip set")
    ));
}

#[test]
fn corpus_runner_compares_a_candidate_only_on_a_speaker_exclusive_partition() {
    let (corpus, labels) = standard_fixture("candidate");
    let mut options = corpus.options(labels.clone(), None);
    options.candidate = Some(Candidate::WithholdAudioOnlySoundRepetitions);
    assert!(matches!(
        run_sep28k_corpus(&options),
        Err(BenchmarkError::NoComparisonPartition)
    ));

    let speakers = corpus.speakers(&[("show:1:1", "a"), ("show:1:2", "b")]);
    let mut options = corpus.options(labels, Some(speakers));
    options.candidate = Some(Candidate::WithholdAudioOnlySoundRepetitions);
    let train = run_sep28k_corpus(&options).unwrap();
    let comparison = train.candidate.as_ref().unwrap();
    assert_eq!(comparison.partition, ComparisonPartition::Train);
    assert_eq!(comparison.paired.clip_count, 1);
    options.comparison_partition = ComparisonPartition::HeldOut;
    let held_out = run_sep28k_corpus(&options).unwrap();
    assert_eq!(
        held_out.candidate.as_ref().unwrap().paired.clip_count,
        held_out.held_out.as_ref().unwrap().clip_count
    );
}

#[test]
fn prolongation_candidate_shares_the_product_abstentions_and_uses_the_macro_f1_rule() {
    assert_eq!(
        Candidate::parse("spectral-stationarity-prolongations"),
        Some(Candidate::SpectralStationarityProlongations)
    );
    assert_eq!(
        Candidate::parse("withhold-audio-only-sound-repetitions"),
        Some(Candidate::WithholdAudioOnlySoundRepetitions)
    );
    assert_eq!(Candidate::parse("unknown"), None);

    // Both detectors withhold audio-only sound repetitions; abstentions they share are no
    // coverage cost, so the candidate is judged by the macro-F1 rule.
    let clip = |id: &str, abstained: Vec<StutterKind>| BenchmarkClip {
        id: id.to_string(),
        speaker_id: Some(id.to_string()),
        duration_seconds: 3.0,
        reference_kinds: vec![StutterKind::SoundRepetition],
        predicted_kinds: Vec::new(),
        abstained_kinds: abstained,
        predicted_probabilities: None,
    };
    let both = vec![
        clip("a", vec![StutterKind::SoundRepetition]),
        clip("b", vec![StutterKind::SoundRepetition]),
    ];
    let comparison = paired_comparison((&inputs(), &both), (&inputs(), &both)).unwrap();
    assert!(comparison.coverage_cost.is_empty());
    assert_eq!(comparison.promotion.rule, "macroF1");
}

#[test]
fn block_candidate_abstains_on_audio_only_blocks_that_the_baseline_predicts() {
    assert_eq!(
        Candidate::parse("withhold-audio-only-blocks"),
        Some(Candidate::WithholdAudioOnlyBlocks)
    );
    let tone = |seconds: f64| {
        (0..(16_000.0 * seconds) as usize)
            .map(|index| (index as f32 * 220.0 * std::f32::consts::TAU / 16_000.0).sin() * 0.4)
            .collect::<Vec<_>>()
    };
    let mut samples = tone(0.6);
    samples.extend(vec![0.0; 12_800]);
    samples.extend(tone(0.6));
    let report = analyze_speech_session_with(
        AnalyzeSpeechRequest {
            segments: Vec::new(),
            pauses: Vec::new(),
            session_started_at: None,
            samples: Some(samples),
            sample_rate: Some(16_000),
            audio_start_seconds: 0.0,
        },
        PRODUCT_DETECTOR,
    )
    .unwrap();

    let outputs = DetectorOutputs::of(
        &report,
        EvidencePolicy::WITHHOLD_SOUND_REPETITIONS,
        EvidencePolicy::WITHHOLD_SOUND_REPETITIONS_AND_BLOCKS,
    );
    assert!(outputs.baseline_predicted.contains(&StutterKind::Block));
    assert!(!outputs.baseline_abstained.contains(&StutterKind::Block));
    assert!(!outputs.candidate_predicted.contains(&StutterKind::Block));
    assert!(outputs.candidate_abstained.contains(&StutterKind::Block));
    // The product's own view is the candidate's.
    let product = DetectorOutputs::of(
        &report,
        PRODUCT_DETECTOR.evidence,
        PRODUCT_DETECTOR.evidence,
    );
    assert_eq!(product.baseline_abstained, outputs.candidate_abstained);
}
