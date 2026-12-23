// Speech analysis: the desktop or compute-client run and its fallback.
import { type AnalyzedSpeech, ON_DEVICE_ANALYZER } from "@stutter-tracker/compute-client";
import {
  type AnalyzerIdentity,
  audioFingerprint,
  emptyReport,
  fallbackAnalyze,
  observationFingerprint,
  type AnalysisReport,
  type AnalyzeSpeechRequest,
  type BlockerStats,
  type SpeechStats,
  resampleSamples,
} from "@stutter-tracker/shared";
import { invoke } from "@tauri-apps/api/core";
import { measureCaptureOnDevice } from "../audio/captureKernel";
import type { SampleSource } from "../audio/captureSamples";
import {
  ANALYSIS_WINDOW_SECONDS,
  TRANSCRIPTION_TARGET_SAMPLE_RATE,
  computeClient,
  isDesktopApp,
} from "./config";

async function analyze(request: AnalyzeSpeechRequest): Promise<AnalyzedSpeech> {
  if (!isDesktopApp()) {
    return computeClient.analyzeSpeechSessionRun(request);
  }
  const report = await invoke<AnalysisReport & { analyzerVersion?: string }>(
    "analyze_speech_session",
    { request },
  );
  return { report, analyzer: desktopAnalyzer(report.analyzerVersion) };
}

/** The desktop command reports its detector version; older desktop builds leave it unknown. */
export function desktopAnalyzer(version: string | undefined): AnalyzerIdentity {
  return {
    producer: "desktopNative",
    algorithm: "analyze_speech_session",
    version: version ?? null,
  };
}

export async function analyzeWithFallback(request: AnalyzeSpeechRequest): Promise<
  AnalyzedSpeech & {
    usedAudio: boolean;
    inputId: string;
    audioId: string | null;
    runId: string;
    createdAt: string;
  }
> {
  const usedAudio = Boolean(request.samples?.length && request.sampleRate);
  // Minted here, where the analyzer actually runs, so a cached result keeps its identity.
  const provenance = {
    runId: crypto.randomUUID(),
    createdAt: new Date().toISOString(),
    usedAudio,
    audioId:
      usedAudio && request.samples && request.sampleRate
        ? audioFingerprint(request.samples, request.sampleRate)
        : null,
    inputId: observationFingerprint(request.segments, request.pauses),
  };
  // An on-device analysis (the compute client's own fallback, or this one) measures the analyzed
  // audio window with the WASM kernel; without a kernel the run stays unmeasured. Metrics reported
  // by the desktop app or a compute server are kept as they are.
  const measuredOnDevice = async ({
    report,
    analyzer,
  }: AnalyzedSpeech): Promise<AnalyzedSpeech> => {
    if (
      analyzer.producer !== ON_DEVICE_ANALYZER.producer ||
      report.captureMetrics ||
      !usedAudio ||
      !request.samples ||
      !request.sampleRate
    ) {
      return { report, analyzer };
    }
    const captureMetrics = await measureCaptureOnDevice(request.samples, request.sampleRate);
    return { report: captureMetrics ? { ...report, captureMetrics } : report, analyzer };
  };
  let analyzed: AnalyzedSpeech;
  try {
    analyzed = await analyze(request);
  } catch {
    analyzed = { report: fallbackAnalyze(request), analyzer: ON_DEVICE_ANALYZER };
  }
  return { ...(await measuredOnDevice(analyzed)), ...provenance };
}

export function analysisAudioPayload(samples: SampleSource, sampleRate: number) {
  if (!samples.length || sampleRate <= 0) {
    return {};
  }
  const maxSourceSamples = Math.floor(sampleRate * ANALYSIS_WINDOW_SECONDS);
  const capped = samples.slice(Math.max(0, samples.length - maxSourceSamples));
  return {
    samples: resampleSamples(capped, sampleRate, TRANSCRIPTION_TARGET_SAMPLE_RATE),
    sampleRate: TRANSCRIPTION_TARGET_SAMPLE_RATE,
  };
}

export function normalizedSpeechStats(report: AnalysisReport): SpeechStats {
  return report.speechStats ?? emptyReport().speechStats;
}

export function normalizedBlockerStats(report: AnalysisReport): BlockerStats {
  return report.blockerStats ?? emptyReport().blockerStats;
}
