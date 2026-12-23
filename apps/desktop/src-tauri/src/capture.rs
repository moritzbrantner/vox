//! Capture-quality measurement: the audio-analysis kernel over the window native analysis reads.
//! The analyzer, file transcription and the compute worker all measure through this module.

use audio_analysis_core::{capture_metrics, CaptureMetrics, CaptureMetricsConfig};
use serde::Deserialize;

use crate::speech_analysis::SpeechAnalysisError;

type Result<T> = std::result::Result<T, SpeechAnalysisError>;

/// Seconds of request audio the acoustic analysis reads; capture metrics cover the same window.
pub(crate) const ANALYZED_AUDIO_SECONDS: usize = 90;

pub(crate) fn measure_analyzed_window(samples: &[f32], sample_rate: u32) -> Result<CaptureMetrics> {
    measure_analyzed_interleaved_window(samples, sample_rate, 1)
}

/// Interleaved samples per channel count that native analysis measures: the first
/// `ANALYZED_AUDIO_SECONDS` of the audio.
pub(crate) fn analyzed_window_len(sample_rate: u32, channels: u16) -> usize {
    (sample_rate as usize)
        .saturating_mul(ANALYZED_AUDIO_SECONDS)
        .saturating_mul(usize::from(channels))
}

/// The capture measurement of native analysis, for interleaved audio of `channels` channels:
/// the same kernel, configuration and analyzed window.
pub(crate) fn measure_analyzed_interleaved_window(
    samples: &[f32],
    sample_rate: u32,
    channels: u16,
) -> Result<CaptureMetrics> {
    let window = samples
        .len()
        .min(analyzed_window_len(sample_rate, channels));
    capture_metrics(
        &samples[..window],
        sample_rate,
        channels,
        &CaptureMetricsConfig::default(),
    )
    .map_err(|error| SpeechAnalysisError::Invalid(error.to_string()))
}

/// Mono analysis audio, as sent with an analysis request.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CaptureMetricsRequest {
    pub samples: Vec<f32>,
    pub sample_rate: u32,
}

/// The capture observations native analysis reports for the same audio, for analysis paths that
/// do not run the native analyzer (the compute server's shared analyzer).
pub fn capture_metrics_impl(request: CaptureMetricsRequest) -> Result<CaptureMetrics> {
    measure_analyzed_window(&request.samples, request.sample_rate)
}
