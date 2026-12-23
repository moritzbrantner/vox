// Transcription engines, their model catalog and the transcription requests and results.
import type { TranscriptSegment } from "./analysisReport";
import transcriptionModels from "./transcriptionModels.json";

export type TranscriptionEngineId = "browser" | "whisperCpp" | "whisperCli" | "fasterWhisper";

/**
 * Where the whisper.cpp engine may run: "auto" uses the GPU (native-whisperx on CUDA) when one
 * is usable and falls back to the CPU; "cpu" never tries the GPU.
 */
export type TranscriptionDevicePreference = "auto" | "cpu";

/** The backend and device that produced a transcript (whisper.cpp engine only). */
export type TranscriptCompute = {
  backend: "nativeWhisperx" | "whisperCpp";
  device: "cuda" | "cpu";
  /** Why the GPU was not used although it was allowed. */
  gpuUnavailableReason?: string;
};

export const COMPUTE_BACKEND_LABELS: Record<TranscriptCompute["backend"], string> = {
  nativeWhisperx: "native-whisperx",
  whisperCpp: "whisper.cpp",
};

/** "native-whisperx on CUDA", or "whisper.cpp on CPU". */
export function describeCompute(compute: TranscriptCompute) {
  return `${COMPUTE_BACKEND_LABELS[compute.backend]} on ${compute.device === "cuda" ? "CUDA" : "CPU"}`;
}

export type TranscriptionSettings = {
  engine: TranscriptionEngineId;
  model: string;
  device: TranscriptionDevicePreference;
};

export type TranscriptionEngine = {
  id: TranscriptionEngineId;
  label: string;
  mode: string;
  nativeOnly: boolean;
  models: string[];
};

export type TranscriptionModelStatus = {
  id: string;
  label: string;
  cached: boolean;
  downloadable: boolean;
  /**
   * "unknown" when the status could not be checked (for example, the compute server is
   * unreachable); `cached`/`downloadable` are then placeholders, not facts.
   */
  availability?: "unknown";
  /** Outcome of the last failed preparation (download) of a model that is not cached. */
  preparation?: ModelPreparationFailure;
};

export type ModelPreparationFailure = "canceled" | "interrupted" | "failed";

/** Classifies a failed model download by its error text; never treats it as prepared. */
export function modelPreparationFailure(error: unknown): ModelPreparationFailure {
  const text = (error instanceof Error ? error.message : String(error)).toLowerCase();
  if (/cancel|abort/.test(text)) {
    return "canceled";
  }
  if (/network|connection|reset|interrupt|timed? ?out|offline|incomplete|partial|eof/.test(text)) {
    return "interrupted";
  }
  return "failed";
}

/** Model statuses whose availability could not be checked. */
export function uncheckedModelStatuses(engine: TranscriptionEngineId): TranscriptionModelStatus[] {
  return staticModelStatuses(engine).map((model) =>
    engine === "browser" ? model : { ...model, availability: "unknown" as const },
  );
}

/** The transcription engine and model that produced a transcript. */
export type TranscriptionModelIdentity = {
  engine: TranscriptionEngineId;
  model: string;
};

export type TranscriptionProgressEvent = {
  phase: string;
  message: string;
  model?: string;
  progress?: number;
};

export type TranscribeAudioRequest = {
  samples: number[];
  sampleRate: number;
  provider: TranscriptionEngineId;
  model: string;
  language?: string;
  /** Defaults to "auto". */
  device?: TranscriptionDevicePreference;
};

export type TranscribeAudioResult = {
  text?: string | null;
  language?: string | null;
  segments: TranscriptSegment[];
  provider: TranscriptionEngineId;
  model: string;
  /** whisper.cpp engine only: the backend and device that ran it. */
  compute?: TranscriptCompute;
  /**
   * File transcription only: audio-analysis capture observations of the decoded upload, measured
   * as native analysis measures its audio. Absent when the server could not measure the file.
   */
  captureMetrics?: import("./capture").MeasuredCaptureMetrics;
};

/**
 * The model lists live in `transcriptionModels.json`, which the native worker compiles in. For
 * whisper.cpp the list is what the apps offer; the worker reports every model it can run.
 */
export const TRANSCRIPTION_ENGINES: TranscriptionEngine[] = [
  {
    id: "browser",
    label: "Browser Speech",
    mode: "Live",
    nativeOnly: false,
    models: ["default"],
  },
  {
    id: "whisperCpp",
    label: "whisper.cpp",
    mode: "Chunked",
    nativeOnly: true,
    models: transcriptionModels.whisperCpp,
  },
  {
    id: "whisperCli",
    label: "Whisper CLI",
    mode: "Chunked",
    nativeOnly: true,
    models: transcriptionModels.whisperCli,
  },
  {
    id: "fasterWhisper",
    label: "Faster-Whisper",
    mode: "Chunked",
    nativeOnly: true,
    models: transcriptionModels.fasterWhisper,
  },
];

/** The model the native apps start with. */
export const DEFAULT_WHISPER_CPP_MODEL = "base.en";

export function staticModelStatuses(engine: TranscriptionEngineId): TranscriptionModelStatus[] {
  return getTranscriptionEngine(engine).models.map((model) => ({
    id: model,
    label: model,
    cached: engine === "browser",
    downloadable: false,
  }));
}

export function getTranscriptionEngine(id: TranscriptionEngineId) {
  return TRANSCRIPTION_ENGINES.find((engine) => engine.id === id) ?? TRANSCRIPTION_ENGINES[0];
}
