//! Voiceprints and speaker profiles: enrolling a speaker and matching audio against profiles.

use audio_analysis_recognition::{
    AudioEmbedding, AudioEmbeddingExtractor, AudioMatchOptions, AudioReference,
    AudioReferenceLibrary, SpectralAudioEmbedder, SpectralEmbeddingConfig,
};
use serde::{Deserialize, Serialize};

use crate::speech_analysis::SpeechAnalysisError;

type Result<T> = std::result::Result<T, SpeechAnalysisError>;

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VoiceprintRequest {
    pub samples: Vec<f32>,
    pub sample_rate: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VoiceprintResult {
    pub embedding: Vec<f32>,
    pub sample_rate: u32,
    pub sample_count: usize,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VoiceMatchRequest {
    pub samples: Vec<f32>,
    pub sample_rate: u32,
    pub reference_embedding: Vec<f32>,
    pub threshold: Option<f32>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct VoiceMatchResult {
    pub score: f32,
    pub is_match: bool,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SpeakerProfileRequest {
    pub id: Option<String>,
    pub label: String,
    pub samples: Vec<f32>,
    pub sample_rate: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SpeakerProfileResult {
    pub id: String,
    pub label: String,
    pub embeddings: Vec<Vec<f32>>,
    pub sample_rate: u32,
    pub sample_count: usize,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SpeakerIdentificationRequest {
    pub samples: Vec<f32>,
    pub sample_rate: u32,
    pub speakers: Vec<SpeakerProfileResult>,
    pub threshold: Option<f32>,
    pub max_results: Option<usize>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SpeakerMatchResult {
    pub speaker_id: String,
    pub label: String,
    pub score: f32,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SpeakerIdentificationResult {
    pub best_match: Option<SpeakerMatchResult>,
    pub matches: Vec<SpeakerMatchResult>,
    pub is_match: bool,
}

pub fn create_voiceprint_impl(request: VoiceprintRequest) -> Result<VoiceprintResult> {
    validate_samples(&request.samples, request.sample_rate)?;
    let embedder = SpectralAudioEmbedder::new(SpectralEmbeddingConfig::default())?;
    let embedding = embedder.embed_samples(&request.samples, request.sample_rate)?;
    Ok(VoiceprintResult {
        embedding: embedding.values().to_vec(),
        sample_rate: request.sample_rate,
        sample_count: request.samples.len(),
    })
}

pub fn compare_voiceprint_impl(request: VoiceMatchRequest) -> Result<VoiceMatchResult> {
    validate_samples(&request.samples, request.sample_rate)?;
    let threshold = request.threshold.unwrap_or(0.82).clamp(-1.0, 1.0);
    let embedder = SpectralAudioEmbedder::new(SpectralEmbeddingConfig::default())?;
    let current = embedder.embed_samples(&request.samples, request.sample_rate)?;
    let reference = AudioEmbedding::new(request.reference_embedding)?;
    let score = current.cosine_similarity(&reference)?;
    Ok(VoiceMatchResult {
        score,
        is_match: score >= threshold,
    })
}

pub fn create_speaker_profile_impl(request: SpeakerProfileRequest) -> Result<SpeakerProfileResult> {
    validate_samples(&request.samples, request.sample_rate)?;
    let label = request.label.trim();
    if label.is_empty() {
        return Err(SpeechAnalysisError::Invalid(
            "speaker label must not be empty".to_string(),
        ));
    }
    let id = request
        .id
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| speaker_id_from_label(label));
    let embedder = SpectralAudioEmbedder::new(SpectralEmbeddingConfig::default())?;
    let embedding = embedder.embed_samples(&request.samples, request.sample_rate)?;
    Ok(SpeakerProfileResult {
        id,
        label: label.to_string(),
        embeddings: vec![embedding.values().to_vec()],
        sample_rate: request.sample_rate,
        sample_count: request.samples.len(),
    })
}

pub fn identify_speaker_impl(
    request: SpeakerIdentificationRequest,
) -> Result<SpeakerIdentificationResult> {
    validate_samples(&request.samples, request.sample_rate)?;
    let threshold = request.threshold.unwrap_or(0.85).clamp(-1.0, 1.0);
    let max_results = request.max_results.unwrap_or(3).max(1);
    let embedder = SpectralAudioEmbedder::new(SpectralEmbeddingConfig::default())?;
    let current = embedder.embed_samples(&request.samples, request.sample_rate)?;
    let library = speaker_library(request.speakers)?;
    if library.is_empty() {
        return Ok(SpeakerIdentificationResult {
            best_match: None,
            matches: Vec::new(),
            is_match: false,
        });
    }
    let options = AudioMatchOptions::new(threshold)?.max_results(max_results);
    let matches = library
        .search(&current, &options)?
        .into_iter()
        .map(|item| SpeakerMatchResult {
            speaker_id: item.reference_id,
            label: item.label,
            score: item.score,
        })
        .collect::<Vec<_>>();
    let best_match = matches.first().cloned();
    Ok(SpeakerIdentificationResult {
        is_match: best_match.is_some(),
        best_match,
        matches,
    })
}

fn validate_samples(samples: &[f32], sample_rate: u32) -> Result<()> {
    if sample_rate == 0 {
        return Err(SpeechAnalysisError::Invalid(
            "sampleRate must be greater than zero".to_string(),
        ));
    }
    if samples.len() < (sample_rate as usize / 4).max(1024) {
        return Err(SpeechAnalysisError::Invalid(
            "at least 250ms of audio samples are required".to_string(),
        ));
    }
    if samples.iter().any(|sample| !sample.is_finite()) {
        return Err(SpeechAnalysisError::Invalid(
            "audio samples must be finite".to_string(),
        ));
    }
    Ok(())
}

fn speaker_library(speakers: Vec<SpeakerProfileResult>) -> Result<AudioReferenceLibrary> {
    let mut library = AudioReferenceLibrary::new();
    for speaker in speakers {
        let mut reference = AudioReference::new(speaker.id, speaker.label);
        for values in speaker.embeddings {
            reference.add_embedding(AudioEmbedding::new(values)?)?;
        }
        library.add_reference(reference)?;
    }
    Ok(library)
}

fn speaker_id_from_label(label: &str) -> String {
    let mut id = label
        .chars()
        .filter_map(|character| {
            if character.is_ascii_alphanumeric() {
                Some(character.to_ascii_lowercase())
            } else if character.is_whitespace() || character == '-' || character == '_' {
                Some('-')
            } else {
                None
            }
        })
        .collect::<String>();
    while id.contains("--") {
        id = id.replace("--", "-");
    }
    let id = id.trim_matches('-');
    if id.is_empty() {
        "speaker".to_string()
    } else {
        id.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::speech_reference::sine;

    #[test]
    fn identifies_enrolled_speaker_profile() {
        let sample_rate = 8_000;
        let samples = sine(440.0, sample_rate, 0.6);
        let profile = create_speaker_profile_impl(SpeakerProfileRequest {
            id: Some("speaker-a".to_string()),
            label: "Speaker A".to_string(),
            samples: samples.clone(),
            sample_rate,
        })
        .unwrap();

        let result = identify_speaker_impl(SpeakerIdentificationRequest {
            samples,
            sample_rate,
            speakers: vec![profile],
            threshold: Some(0.8),
            max_results: Some(1),
        })
        .unwrap();

        assert_eq!(
            result
                .best_match
                .as_ref()
                .map(|item| item.speaker_id.as_str()),
            Some("speaker-a")
        );
        assert!(result.is_match);
    }
}
