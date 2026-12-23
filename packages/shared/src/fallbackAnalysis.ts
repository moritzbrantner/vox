// The reduced analysis for devices and servers without the native analyzer.
import { ANALYSIS_CAPABILITIES } from "./analysisCapabilities";
import {
  type AnalysisReport,
  type AnalyzeSpeechRequest,
  type ChunkAnalysis,
  isWithheldAudioOnly,
  type PauseSpan,
  type PossibleEvent,
  type StutterEvent,
  type StutterKind,
  type TranscriptSegment,
} from "./analysisReport";
import { analyzeAcoustics, fuseEvents } from "./fallbackAcoustics";
import {
  buildBlockerStats,
  chunkWordsPerMinute,
  classifySeverity,
  countedWords,
  eventAppliesToSegment,
  meanFinite,
  pauseBlock,
  pauseOverlapSeconds,
  segmentEvents,
  segmentWords,
  spanSeconds,
  speechStatsFromTotals,
} from "./fallbackDetectors";

/**
 * Reduced analysis shared by the browser and the compute server. Its report names its producer's
 * capabilities, so it is never read as the native evidence-carrying analysis.
 */
export function fallbackAnalyze(
  request: AnalyzeSpeechRequest,
  producer: "onDevice" | "computeServer" = "onDevice",
): AnalysisReport {
  const transcriptEvents: StutterEvent[] = [];
  let wordCount = 0;
  let duration = 0;
  for (const segment of request.segments.filter((item) => item.isFinal)) {
    const words = segmentWords(segment);
    wordCount += countedWords(words);
    duration = Math.max(duration, segment.endSeconds);
    for (const item of segmentEvents(segment, words)) transcriptEvents.push(item);
  }
  for (const pause of request.pauses) {
    duration = Math.max(duration, pause.endSeconds);
    const block = pauseBlock(pause);
    if (block) transcriptEvents.push(block);
  }
  const acoustic = analyzeAcoustics(request);
  if (acoustic) {
    duration = Math.max(
      duration,
      (request.audioStartSeconds ?? 0) + acoustic.stats.analyzedDurationSeconds,
    );
  }
  const fused = fuseEvents(transcriptEvents, acoustic?.events ?? []);
  fused.sort((left, right) => left.startSeconds - right.startSeconds);
  const events = fused.filter((item) => !isWithheldAudioOnly(item));
  const insufficientEvidence = fused
    .filter(isWithheldAudioOnly)
    .map((candidate): PossibleEvent => ({ reason: "audioOnly", candidate }));
  const minutes = Math.max(duration / 60, 1 / 60);
  const rate = events.length / minutes;
  const finalSegments = request.segments.filter((item) => item.isFinal);
  const speakingDurationSeconds = finalSegments.reduce(
    (sum, segment) => sum + spanSeconds(segment),
    0,
  );
  const pauseDurationSeconds = request.pauses.reduce((sum, pause) => sum + spanSeconds(pause), 0);
  return {
    sessionStartedAt: request.sessionStartedAt,
    totalDurationSeconds: duration,
    wordCount,
    stutterCount: events.length,
    stuttersPerMinute: rate,
    severity: classifySeverity(events.length, rate, wordCount),
    speechStats: speechStatsFromTotals(
      duration,
      speakingDurationSeconds,
      pauseDurationSeconds,
      wordCount,
      events.length,
      finalSegments.length,
    ),
    blockerStats: buildBlockerStats(events, duration),
    chunks: buildChunkAnalysis(finalSegments, request.pauses, events),
    events,
    byKind: events.reduce<Partial<Record<StutterKind, number>>>((acc, item) => {
      acc[item.kind] = (acc[item.kind] ?? 0) + 1;
      return acc;
    }, {}),
    acousticStats: acoustic?.stats,
    capabilities: ANALYSIS_CAPABILITIES[producer],
    ...(insufficientEvidence.length > 0 ? { insufficientEvidence } : {}),
  };
}

function buildChunkAnalysis(
  segments: TranscriptSegment[],
  pauses: PauseSpan[],
  events: StutterEvent[],
): ChunkAnalysis[] {
  return segments.map((segment, index) => {
    const wordCount = countedWords(segmentWords(segment));
    const durationSeconds = spanSeconds(segment);
    const chunkEvents = events.filter((eventItem) => eventAppliesToSegment(eventItem, segment));
    return {
      index,
      startSeconds: segment.startSeconds,
      endSeconds: segment.endSeconds,
      durationSeconds,
      text: segment.text,
      wordCount,
      stutterCount: chunkEvents.length,
      blockCount: chunkEvents.filter((eventItem) => eventItem.kind === "block").length,
      fillerCount: chunkEvents.filter((eventItem) => eventItem.kind === "filler").length,
      wordsPerMinute: chunkWordsPerMinute(wordCount, durationSeconds),
      silentPauseSeconds: pauses.reduce(
        (sum, pause) => sum + pauseOverlapSeconds(pause, segment),
        0,
      ),
      averageConfidence: meanFinite([segment.confidence, segment.speakerScore]),
    };
  });
}
