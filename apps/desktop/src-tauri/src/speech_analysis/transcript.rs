//! Events found in the transcript's timed tokens and in the captured pauses.

use crate::speech_pipeline::{pause_id, token_id, INTERPOLATED_TIMING_NOTE};

use super::report::{
    EventEvidence, EventSource, PauseInput, SegmentAlignment, StutterEvent, StutterKind,
    TranscriptSegmentInput,
};

#[derive(Debug, Clone)]
pub struct TimedToken {
    /// Observation id of the token (`speech_pipeline::token_id`).
    pub id: String,
    pub raw: String,
    pub normalized: String,
    pub start_seconds: f64,
    pub end_seconds: f64,
}

/// Tokens of one segment with interpolated times; `segment_index` is the segment's index among
/// all request segments and names the tokens' observation ids.
pub fn timed_tokens(segment_index: usize, segment: &TranscriptSegmentInput) -> Vec<TimedToken> {
    let raw_tokens = segment
        .text
        .split_whitespace()
        .filter(|value| !value.trim().is_empty())
        .collect::<Vec<_>>();
    if raw_tokens.is_empty() {
        return Vec::new();
    }

    let duration = (segment.end_seconds - segment.start_seconds).max(0.01);
    let step = duration / raw_tokens.len() as f64;
    raw_tokens
        .iter()
        .enumerate()
        .map(|(index, raw)| {
            let start_seconds = segment.start_seconds + step * index as f64;
            TimedToken {
                id: String::new(),
                raw: (*raw).to_string(),
                normalized: normalize_token(raw),
                start_seconds,
                end_seconds: (start_seconds + step).min(segment.end_seconds),
            }
        })
        .filter(|token| !token.normalized.is_empty())
        .enumerate()
        .map(|(index, token)| TimedToken {
            id: token_id(segment_index, index),
            ..token
        })
        .collect()
}

/// The transcript events of one final segment, in the batch detector's order: repetitions,
/// prolongations (none for an unaligned segment), fillers.
pub(crate) fn segment_events(
    segment: &TranscriptSegmentInput,
    tokens: &[TimedToken],
) -> Vec<StutterEvent> {
    let mut events = detect_repetitions(tokens);
    let prolongations = detect_prolongations(tokens);
    if segment.alignment == Some(SegmentAlignment::Unaligned) {
        // No timing to place a prolongation in; none is invented.
        events.extend(
            prolongations
                .into_iter()
                .filter(|event| event.kind != StutterKind::Prolongation),
        );
    } else {
        events.extend(prolongations);
    }
    events.extend(detect_fillers(tokens));
    events
}

fn detect_repetitions(tokens: &[TimedToken]) -> Vec<StutterEvent> {
    let mut events = Vec::new();
    let mut index = 0;
    while index + 1 < tokens.len() {
        let token = &tokens[index];
        if token.normalized.is_empty() || is_filler(&token.normalized) {
            index += 1;
            continue;
        }
        let mut run_end = index + 1;
        while run_end < tokens.len() && tokens[run_end].normalized == token.normalized {
            run_end += 1;
        }
        if run_end - index >= 2 {
            let end = &tokens[run_end - 1];
            events.push(StutterEvent {
                kind: StutterKind::WordRepetition,
                start_seconds: token.start_seconds,
                end_seconds: end.end_seconds,
                text: tokens[index..run_end]
                    .iter()
                    .map(|item| item.raw.as_str())
                    .collect::<Vec<_>>()
                    .join(" "),
                detail: "Repeated word sequence".to_string(),
                confidence: 0.86,
                source: Some(EventSource::Transcript),
                acoustic_evidence: None,
                evidence: Some(EventEvidence::new(
                    format!("wordRepetition:{}", token.id),
                    tokens[index..run_end].iter().map(|item| item.id.clone()).collect(),
                    format!(
                        "The same word appears {} times in a row in one final transcript segment; {INTERPOLATED_TIMING_NOTE}",
                        run_end - index
                    ),
                )),
            });
            index = run_end;
            continue;
        }

        if index + 2 < tokens.len() && sound_repetition(token, &tokens[index + 1]) {
            events.push(StutterEvent {
                kind: StutterKind::SoundRepetition,
                start_seconds: token.start_seconds,
                end_seconds: tokens[index + 1].end_seconds,
                text: format!("{} {}", token.raw, tokens[index + 1].raw),
                detail: "Repeated initial sound".to_string(),
                confidence: 0.74,
                source: Some(EventSource::Transcript),
                acoustic_evidence: None,
                evidence: Some(EventEvidence::new(
                    format!("soundRepetition:{}", token.id),
                    vec![token.id.clone(), tokens[index + 1].id.clone()],
                    format!("A short fragment is followed by a word starting with it in one final transcript segment; {INTERPOLATED_TIMING_NOTE}"),
                )),
            });
            index += 2;
            continue;
        }
        index += 1;
    }
    events
}

fn detect_prolongations(tokens: &[TimedToken]) -> Vec<StutterEvent> {
    tokens
        .iter()
        .filter_map(|token| {
            let repeated = longest_character_run(&token.normalized);
            let has_hyphenated_sound = token.raw.matches('-').count() >= 2;
            if repeated >= 4 || has_hyphenated_sound {
                Some(StutterEvent {
                    kind: if has_hyphenated_sound {
                        StutterKind::SoundRepetition
                    } else {
                        StutterKind::Prolongation
                    },
                    start_seconds: token.start_seconds,
                    end_seconds: token.end_seconds,
                    text: token.raw.clone(),
                    detail: if has_hyphenated_sound {
                        "Hyphenated sound repetition".to_string()
                    } else {
                        "Extended sound in word".to_string()
                    },
                    confidence: 0.81,
                    source: Some(EventSource::Transcript),
                    acoustic_evidence: None,
                    evidence: Some(if has_hyphenated_sound {
                        EventEvidence::new(
                            format!("hyphenatedSoundRepetition:{}", token.id),
                            vec![token.id.clone()],
                            format!("The transcript writes the word with two or more hyphenated sound repeats; {INTERPOLATED_TIMING_NOTE}"),
                        )
                    } else {
                        EventEvidence::new(
                            format!("prolongation:{}", token.id),
                            vec![token.id.clone()],
                            format!("The transcript repeats one letter {repeated} times in a row within the word; {INTERPOLATED_TIMING_NOTE}"),
                        )
                    }),
                })
            } else {
                None
            }
        })
        .collect()
}

fn detect_fillers(tokens: &[TimedToken]) -> Vec<StutterEvent> {
    tokens
        .iter()
        .filter(|token| is_filler(&token.normalized))
        .map(|token| StutterEvent {
            kind: StutterKind::Filler,
            start_seconds: token.start_seconds,
            end_seconds: token.end_seconds,
            text: token.raw.clone(),
            detail: "Filler or restart marker".to_string(),
            confidence: 0.61,
            source: Some(EventSource::Transcript),
            acoustic_evidence: None,
            evidence: Some(EventEvidence::new(
                format!("filler:{}", token.id),
                vec![token.id.clone()],
                format!("The transcript token is a listed filler word; {INTERPOLATED_TIMING_NOTE}"),
            )),
        })
        .collect()
}

pub(super) fn detect_blocks(pauses: &[PauseInput]) -> Vec<StutterEvent> {
    pauses
        .iter()
        .enumerate()
        .filter_map(|(index, pause)| block_event(index, pause))
        .collect()
}

/// The block a pause of at least 0.75 s is reported as; `index` is its position in the request.
pub(crate) fn block_event(index: usize, pause: &PauseInput) -> Option<StutterEvent> {
    // A NaN length is no block either.
    let length = pause.end_seconds - pause.start_seconds;
    if length.is_nan() || length < 0.75 {
        return None;
    }
    Some(StutterEvent {
        kind: StutterKind::Block,
        start_seconds: pause.start_seconds,
        end_seconds: pause.end_seconds,
        text: pause
            .after_text
            .clone()
            .unwrap_or_else(|| "pause".to_string()),
        detail: format!(
            "{:.1}s silent pause before speech",
            pause.end_seconds - pause.start_seconds
        ),
        confidence: 0.66,
        source: Some(EventSource::Transcript),
        acoustic_evidence: None,
        evidence: Some(
            if pause.start_seconds.is_finite() && pause.end_seconds.is_finite() {
                EventEvidence::new(
                    format!("block:{}", pause_id(index)),
                    vec![pause_id(index)],
                    "The captured pause lasts at least 0.75 s.".to_string(),
                )
            } else {
                // Kept as the batch detector reports it; a non-finite pause is no observation.
                EventEvidence::new(
                    format!("block:{}", pause_id(index)),
                    Vec::new(),
                    "The captured pause has non-finite timing, so no observation supports this block.".to_string(),
                )
            },
        ),
    })
}

pub(crate) fn sound_repetition(left: &TimedToken, right: &TimedToken) -> bool {
    if left.normalized.len() > 2 || right.normalized.len() < 3 {
        return false;
    }
    right.normalized.starts_with(&left.normalized)
}

pub(super) fn normalize_token(token: &str) -> String {
    token
        .trim_matches(|char: char| !char.is_alphanumeric() && char != '-')
        .to_lowercase()
}

pub(super) fn longest_character_run(value: &str) -> usize {
    let mut previous = '\0';
    let mut current = 0;
    let mut longest = 0;
    for character in value.chars() {
        if character == previous {
            current += 1;
        } else {
            previous = character;
            current = 1;
        }
        longest = longest.max(current);
    }
    longest
}

pub(crate) fn is_filler(token: &str) -> bool {
    matches!(
        token,
        "um" | "uh" | "erm" | "hm" | "hmm" | "like" | "äh" | "ähm" | "eh"
    )
}
