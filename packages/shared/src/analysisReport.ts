// What a speech analysis takes in and reports; every producer and consumer shares these types.
export type TranscriptSegment = {
  text: string;
  startSeconds: number;
  endSeconds: number;
  confidence?: number;
  speakerId?: string;
  speakerLabel?: string;
  speakerScore?: number;
  isFinal: boolean;
  /**
   * "unaligned" when the recognizer gave no timing for this text (browser speech) or its timing
   * is unusable: `startSeconds`/`endSeconds` then only order the segment and are never shown or
   * used to time block/prolongation events. Absent means the recognizer's own segment timing.
   */
  alignment?: "unaligned";
};

export type PauseSpan = {
  startSeconds: number;
  endSeconds: number;
  afterText?: string;
};

export type StutterKind =
  | "wordRepetition"
  | "soundRepetition"
  | "prolongation"
  | "block"
  | "filler";

export type StutterEvent = {
  kind: StutterKind;
  startSeconds: number;
  endSeconds: number;
  text: string;
  detail: string;
  confidence: number;
  source?: "transcript" | "acoustic" | "fused";
  acousticEvidence?: AcousticEvidence;
  /**
   * Native analysis only, for stages on the typed evidence path: a stable event id, the
   * observations (in `AnalysisReport.observations`) it rests on and why it was decided.
   */
  evidence?: EventEvidence;
};

export type EventEvidence = {
  id: string;
  supporting: string[];
  /** Observations that speak against the decision without overturning it; absent when none. */
  conflicting?: string[];
  explanation: string;
};

export type ObservationChannel = "transcript" | "pause" | "acoustic" | "speaker";

/** A missing channel, or uncovered part of the timeline, is never evidence of absence. */
export type MissingObservationReason =
  | "noAudio"
  | "audioTooShortForAnalysis"
  | "beyondAnalyzedAudioWindow"
  | "noFinalTranscript"
  | "noSpeakerAttribution";

/** Product-level observation with a stable id derived from its position in the input. */
export type SpeechObservation = {
  id: string;
  channel: ObservationChannel;
  startSeconds: number;
  endSeconds: number;
  /** Interpolated times are estimates spread over a segment, not measurements. */
  timing: "observed" | "interpolatedWithinSegment" | "session";
  confidence?: number;
} & (
  | { type: "transcriptToken"; raw: string; normalized: string; segment: number; token: number }
  | { type: "pause"; index: number; afterText?: string }
  | { type: "audioWindow"; sampleCount: number; sampleRate: number }
  /** Energy voice activity: someone spoke; identity is never inferred from it. */
  | { type: "speechActivity"; index: number; attribution: "unattributed"; score: number }
  | { type: "onset"; index: number; strength: number }
  | { type: "missing"; reason: MissingObservationReason }
);

export type AcousticEvidence = {
  energyRms?: number;
  silenceSeconds?: number;
  onsetCount?: number;
  onsetRate?: number;
  pitchMeanHz?: number | null;
  pitchStability?: number | null;
  spectralCentroidHz?: number;
  zeroCrossingRate?: number;
};

export type AcousticStats = {
  analyzedDurationSeconds: number;
  speechDurationSeconds: number;
  silenceDurationSeconds: number;
  voiceActivityRatio: number;
  onsetCount: number;
  meanOnsetRate: number;
  meanRms: number;
  noiseFloorRms: number;
};

export type AnalysisReport = {
  sessionStartedAt?: string;
  totalDurationSeconds: number;
  wordCount: number;
  stutterCount: number;
  stuttersPerMinute: number;
  severity: "none" | "mild" | "moderate" | "high";
  speechStats: SpeechStats;
  blockerStats: BlockerStats;
  chunks: ChunkAnalysis[];
  events: StutterEvent[];
  byKind: Partial<Record<StutterKind, number>>;
  acousticStats?: AcousticStats;
  /**
   * audio-analysis capture observations of the analyzed audio window (native analysis, the
   * compute server's audio-backed analysis, or the mobile app's measured upload).
   */
  captureMetrics?: import("./capture").MeasuredCaptureMetrics;
  /** Capture-quality gate of the run; reports without it predate the gate. */
  captureQuality?: import("./capture").RunCaptureQuality;
  /**
   * Silero speech/non-speech evidence of the capture (desktop only). Absent when the run had no
   * acoustic VAD; see `latestVoiceActivity` for the newest run that has it.
   */
  voiceActivity?: import("./voiceActivity").VoiceActivityEvidence;
  /**
   * How the incremental analysis during recording compared with this batch analysis of the same
   * final transcript and pauses (desktop only). Absent for runs not made right after a capture.
   */
  liveAnalysis?: import("./liveAnalysis").LiveAnalysisEvidence;
  /**
   * Native analysis only: observations that events cite, plus explicit missing channels.
   * Absent from the shared fallback and older reports, which do not produce typed evidence.
   */
  observations?: SpeechObservation[];
  /**
   * Which outputs the producing analyzer supports (see `ANALYSIS_CAPABILITIES`). Absent from
   * reports that predate it; their capabilities are unknown, not full.
   */
  capabilities?: import("./analysisCapabilities").AnalysisCapabilities;
  /**
   * Detections withheld for insufficient evidence ("possible – not enough evidence"). They are
   * not events: every count, rate and trend leaves them out. Absent when there are none and in
   * reports that predate it.
   */
  insufficientEvidence?: PossibleEvent[];
};

/** Why a detection was withheld: `audioOnly` means only the audio supports it. */
export type InsufficientEvidenceReason = "audioOnly";

/** A withheld detection and the candidate it was withheld from, with that candidate's evidence. */
export type PossibleEvent = {
  reason: InsufficientEvidenceReason;
  candidate: StutterEvent;
};

/**
 * Sound repetitions and blocks found in the audio alone are withheld. On SEP-28k, repeated onset
 * bursts fire on fluent speech about as often as on sound repetitions, and no silent-gap rule
 * separates blocks from thinking pauses, turn-taking gaps or quiet input
 * (`docs/benchmarks/sep28k-sound-repetition.md`, `docs/benchmarks/sep28k-block.md`).
 */
export function isWithheldAudioOnly(eventItem: StutterEvent): boolean {
  return (
    (eventItem.kind === "soundRepetition" || eventItem.kind === "block") &&
    eventItem.source === "acoustic"
  );
}

export type SpeechStats = {
  speakingDurationSeconds: number;
  pauseDurationSeconds: number;
  wordsPerMinute: number;
  articulationRateWpm: number;
  meanChunkWords: number;
  meanChunkDurationSeconds: number;
  eventDensityPer100Words: number;
  fluencyPercentage: number;
};

export type BlockerStats = {
  blockCount: number;
  totalBlockSeconds: number;
  averageBlockSeconds: number;
  longestBlockSeconds: number;
  blocksPerMinute: number;
  blockedTimePercentage: number;
};

export type ChunkAnalysis = {
  index: number;
  startSeconds: number;
  endSeconds: number;
  durationSeconds: number;
  text: string;
  wordCount: number;
  stutterCount: number;
  blockCount: number;
  fillerCount: number;
  wordsPerMinute: number;
  silentPauseSeconds: number;
  averageConfidence?: number | null;
};

export type AnalyzeSpeechRequest = {
  segments: TranscriptSegment[];
  pauses: PauseSpan[];
  sessionStartedAt?: string;
  samples?: number[];
  sampleRate?: number;
  /**
   * Session time of the first sample. Long captures send only their end, and the transcript and
   * pauses are timed from the start of the session. Absent means 0.
   */
  audioStartSeconds?: number;
};

export function emptyReport(): AnalysisReport {
  return {
    totalDurationSeconds: 0,
    wordCount: 0,
    stutterCount: 0,
    stuttersPerMinute: 0,
    severity: "none",
    speechStats: emptySpeechStats(),
    blockerStats: emptyBlockerStats(),
    chunks: [],
    events: [],
    byKind: {},
  };
}

function emptySpeechStats(): SpeechStats {
  return {
    speakingDurationSeconds: 0,
    pauseDurationSeconds: 0,
    wordsPerMinute: 0,
    articulationRateWpm: 0,
    meanChunkWords: 0,
    meanChunkDurationSeconds: 0,
    eventDensityPer100Words: 0,
    fluencyPercentage: 100,
  };
}

function emptyBlockerStats(): BlockerStats {
  return {
    blockCount: 0,
    totalBlockSeconds: 0,
    averageBlockSeconds: 0,
    longestBlockSeconds: 0,
    blocksPerMinute: 0,
    blockedTimePercentage: 0,
  };
}
