# SEP-28k: withholding audio-only blocks

This is the third #27 slice, after [sound repetitions](sep28k-sound-repetition.md) and [prolongations](sep28k-prolongation.md). The machine-readable aggregates are in [`sep28k-block.json`](sep28k-block.json). No audio, clip ids or clip-level outputs are committed.

**Result:** the audio block rule is at chance. It looks for a silent gap of 0.5–1.25 s between two speech-activity intervals. Its held-out block precision is 0.139, against a block prevalence of 0.134. No transparent silent-gap rule that was tried on the training partition does better. The training partition also shows that the rule fires on 41% of the clips the annotators marked as a natural pause.

The candidate therefore stops reporting these gaps as blocks. They become "possible block – not enough evidence (audio only)". On the held-out speakers this lowers the fluent false-positive rate from 0.277 to 0.098, a paired difference of −0.180 (95% interval −0.275 to −0.164). No other kind changes. Under the owner's rule for abstaining candidates (STUTTER_BENCH.md, criterion 6) the candidate is **promoted**. The product now withholds audio-only blocks (`EvidencePolicy::WITHHOLD_SOUND_REPETITIONS_AND_BLOCKS`, analyzer version 4).

Coverage cost: held-out block recall drops from 0.217 to 0, and there is a block decision on 79.0% of held-out clips.

## Inputs

These are the same inputs as the two earlier runs, with identical hashes:

|               |                                                                                                                                                                                                                                                                                                                                                                      |
| ------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Labels        | `labels-with-speaker.csv`, SHA-256 `a9eb53e2…0e81be`                                                                                                                                                                                                                                                                                                                 |
| Speakers      | `speakers.csv`, SHA-256 `ccae0b79…f30b34`: 497 speakers. SEP-28k-E clustered them; nobody verified them by hand                                                                                                                                                                                                                                                      |
| Audio         | `~/.cache/sep28k`, re-downloaded with `scripts/sep28k-download.py`: 258 of 385 episodes, 20,906 clips, for personal non-commercial evaluation. Scored-audio SHA-256 `9f5ea5d1…fbdb44`                                                                                                                                                                                |
| Detector      | Commit `a4e2595`, source mode with audio-analysis `d7c7802`, moenarch-foundation `cf8d6f1`, nlp-stack `7da2af6` (the committed pins). The run is marked `dirty`. On `main`, source mode does not resolve (#202), so for this run only, `Cargo.toml` and `Cargo.lock` came from before Renovate #173, with `media-core = "=0.1.0"`. The detector code was not changed |
| Configuration | Clip audio only, no transcript; 2-of-3 vote threshold; partition seed `sep28k-partition-v1`. Training partition: 9,462 clips from 224 speakers. Held-out partition: 8,930 clips from 57 speakers                                                                                                                                                                     |

To reproduce:

```bash
bun run benchmark:stutter:corpus --labels ~/.cache/sep28k/labels-with-speaker.csv \
  --clips ~/.cache/sep28k/clips --speakers ~/.cache/sep28k/speakers.csv \
  --candidate withhold-audio-only-blocks --compare-on held-out --out report.json
```

Both sides come from one product analysis per clip:

- The baseline is `EvidencePolicy::WITHHOLD_SOUND_REPETITIONS`, the product before this slice.
- The candidate also withholds audio-only blocks.

## Looking for a better rule first (training partition only)

The issue asks for transparent rules to be compared before anything else. The training clips were analyzed with the product's own frames, speech-activity intervals and onsets. Every gap between two intervals was then scored. Block prevalence on the training partition is 0.120.

Each feature below was scored by AUC for separating block clips from all other clips:

| Feature                                                            | AUC   |
| ------------------------------------------------------------------ | ----- |
| Number of gaps of at least 0.15 s                                  | 0.573 |
| Mean energy in gaps of at least 0.3 s, relative to the noise floor | 0.573 |
| Gaps of at least 0.3 s in the middle of the clip                   | 0.567 |
| Zero-crossing rate in the gap (breath or noise)                    | 0.560 |
| Energy of the onset after the gap                                  | 0.557 |
| Longest gap                                                        | 0.547 |
| Longest fully silent gap                                           | 0.525 |
| Short gaps after a short sound (tense stops, 0.15–0.5 s)           | 0.533 |
| Low speech-activity ratio                                          | 0.602 |

The low speech-activity ratio is scored inverted (a lower ratio means a block is more likely). A grid also covered gap length (minimum 0.1–0.5 s, maximum 0.5–3 s), the number of gaps (1–3), full silence or any energy, and a speech-activity ratio threshold. The best training F1 in that grid is 0.25, at precision 0.17 (speech-activity ratio below 0.5). Every other variant reaches higher F1 only by flagging more clips. Precision stays between 0.12 and 0.17, so none is meaningfully above prevalence. The current rule has precision 0.123 and recall 0.288, and it flags 27.8% of fluent clips. No rule was worth a held-out run, so the candidate is the abstention.

A small learned classifier was not tried. Training on SEP-28k needs its own rights review (see the dataset card).

## Development comparison (training partition, 9,462 clips)

|                                       | Withhold sound repetitions (baseline) | Also withhold blocks              |
| ------------------------------------- | ------------------------------------- | --------------------------------- |
| Block precision / recall / F1         | 0.123 / 0.288 / 0.173                 | — / 0 / 0 (2,642 clips abstained) |
| Fluent false-positive rate (any kind) | 0.330                                 | 0.092                             |

The paired difference in the fluent false-positive rate is −0.239 (95% interval −0.269 to −0.192).

## Held-out comparison (8,930 clips, 57 speakers)

The comparison uses a paired speaker bootstrap: 1,000 shared resamples, seed `sep28k-paired-bootstrap-v1`.

|                            | Withhold sound repetitions (baseline) | Also withhold blocks |
| -------------------------- | ------------------------------------- | -------------------- |
| Block precision            | 0.139                                 | —                    |
| Block recall               | 0.217                                 | 0                    |
| Block F1                   | 0.169                                 | 0                    |
| Block coverage             | 1.000                                 | 0.790                |
| Macro F1                   | 0.107                                 | 0.073                |
| Micro F1                   | 0.144                                 | 0.113                |
| Fluent false-positive rate | 0.277                                 | 0.098                |

| Criterion 6                                                                 | Result                                                                                                  | Met |
| --------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------- | --- |
| The fluent false-positive rate drops, and the paired interval excludes zero | −0.180 [−0.275, −0.164]                                                                                 | yes |
| No other kind's F1 or precision regresses                                   | prolongation: exactly 0 [0, 0]. Word and sound repetition and filler are never predicted by either side | yes |
| The coverage cost is reported                                               | block recall 0.217 → 0; decision on 79.0% of clips (1,879 abstained)                                    | yes |
| Comparable inputs                                                           | identical label, mapping and audio hashes, and the same vote threshold                                  | yes |

**Promoted.** Criterion 2 (macro F1) does not apply to an abstaining candidate. Macro F1 falls by 0.034 [−0.035, −0.022] because the withheld blocks now count as misses. The intervals resample speakers, so they include speaker-to-speaker variation. Speakers are not reported one by one.

**Robustness challenge set:** 1,030 clips flagged for poor audio, hard-to-understand speech or music. They are reported only and were not used for the decision.

- Fluent false-positive rate: 0.217 → 0.113.
- Block F1: 0.165 → 0, with a decision on 86.1% of clips.

## What changed in the product

- **Audio-only blocks are withheld.** A silent gap that only the audio supports is no longer an event. It appears in the analysis details as "possible block – not enough evidence (audio only)", with the speech-activity intervals, onsets and pauses it cites. Counts, rates, severity, block statistics, chunks and trends leave it out. Its explanation now says that audio alone cannot tell a block from a thinking pause, a turn-taking gap or quiet input.
- **Blocks with a captured pause are unchanged.** A pause of at least 0.75 s from the capture is still a block. An acoustic gap that overlaps such a pause fuses with it and stays an event.
- **Evidence policy.** `EvidencePolicy` now lists the kinds it withholds. It replaces the earlier two-variant enum.
- **Shared fallback.** The browser and compute-server fallback withholds its audio-only blocks the same way (`isWithheldAudioOnly`).

## Limitations

- **Labels.** SEP-28k labels are clip-level votes by three non-clinician annotators, not a clinical reference. Event timing is not evaluated.
- **Pause-derived blocks are not evaluated.** SEP-28k has no transcripts or captured pauses, so this run cannot measure blocks backed by a captured pause. A pause of 0.75 s or more is also only silence. Telling it apart from a thinking pause or a turn-taking gap needs other evidence: self-report, reviewed labels, transcript context or the speaker's own pattern. That is still open in #27.
- **Coverage.** 127 of 385 episodes were unavailable, and the SEP-28k-E speakers come from clustering.
- **Still open in #27:** word repetitions (they need transcripts, #26), pause-derived blocks with self-report and reviewed labels, and calibration.
