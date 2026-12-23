// The audio part of the shared fallback analysis: frame energy, speech spans and onsets, the
// detectors that run on them and their fusion with the transcript events.
import type {
  AcousticStats,
  AnalyzeSpeechRequest,
  StutterEvent,
  TranscriptSegment,
} from "./analysisReport";
import { event, isFiller, isNearDuplicate, normalize, overlaps } from "./fallbackDetectors";
import { resampleSamples } from "./resample";

type AcousticFrame = {
  startSeconds: number;
  endSeconds: number;
  rms: number;
  zcr: number;
};

type AcousticOnset = {
  timestampSeconds: number;
  strength: number;
};

type AcousticAnalysis = {
  stats: AcousticStats;
  events: StutterEvent[];
  frames: AcousticFrame[];
  speechSpans: Array<{ startSeconds: number; endSeconds: number; score: number }>;
  onsets: AcousticOnset[];
};

export function analyzeAcoustics(request: AnalyzeSpeechRequest): AcousticAnalysis | null {
  if (!request.samples && request.sampleRate == null) {
    return null;
  }
  if (!request.samples || request.sampleRate == null) {
    throw new Error("samples and sampleRate must be provided together");
  }
  if (!Number.isFinite(request.sampleRate) || request.sampleRate <= 0) {
    throw new Error("sampleRate must be greater than zero");
  }
  if (request.samples.length < request.sampleRate / 4) {
    throw new Error("at least 250ms of audio samples are required");
  }
  if (request.samples.some((sample) => !Number.isFinite(sample))) {
    throw new Error("audio samples must be finite");
  }

  const targetSampleRate = 16_000;
  const samples = resampleSamples(
    request.samples.map((sample) => Math.max(-1, Math.min(1, sample))),
    request.sampleRate,
    targetSampleRate,
  ).slice(0, targetSampleRate * 90);
  const frameSamples = Math.max(1, Math.round(targetSampleRate * 0.03));
  const hopSamples = Math.max(1, Math.round(targetSampleRate * 0.01));
  const frames = frameAudio(
    samples,
    targetSampleRate,
    frameSamples,
    hopSamples,
    request.audioStartSeconds ?? 0,
  );
  if (!frames.length) {
    return null;
  }

  const rmsValues = frames.map((frame) => frame.rms);
  const noiseFloorRms = percentile(rmsValues, 0.2);
  const meanRms = rmsValues.reduce((sum, value) => sum + value, 0) / rmsValues.length;
  const speechThreshold = Math.min(
    Math.max(noiseFloorRms * 3, 0.01),
    Math.max(meanRms * 0.8, 0.01),
  );
  const silenceThreshold = Math.max(noiseFloorRms * 1.5, 0.006);
  const speechSpans = detectSpeechSpans(frames, speechThreshold, 0.08, 0.08);
  const onsets = detectAcousticOnsets(frames);
  const events = [
    ...detectAcousticBlocks(frames, speechSpans, onsets, request, silenceThreshold),
    ...detectAcousticProlongations(frames, speechSpans, onsets, request),
    ...detectAcousticRepetitions(frames, onsets, request),
  ];
  addFillerEvidence(events, request, frames, speechThreshold);

  const speechDurationSeconds = speechSpans.reduce(
    (sum, span) => sum + Math.max(0, span.endSeconds - span.startSeconds),
    0,
  );
  const analyzedDurationSeconds = samples.length / targetSampleRate;
  const stats: AcousticStats = {
    analyzedDurationSeconds,
    speechDurationSeconds,
    silenceDurationSeconds: Math.max(0, analyzedDurationSeconds - speechDurationSeconds),
    voiceActivityRatio: analyzedDurationSeconds
      ? speechDurationSeconds / analyzedDurationSeconds
      : 0,
    onsetCount: onsets.length,
    meanOnsetRate: analyzedDurationSeconds ? onsets.length / analyzedDurationSeconds : 0,
    meanRms,
    noiseFloorRms,
  };
  return { stats, events, frames, speechSpans, onsets };
}

function frameAudio(
  samples: number[],
  sampleRate: number,
  frameSamples: number,
  hopSamples: number,
  audioStartSeconds: number,
): AcousticFrame[] {
  const frames: AcousticFrame[] = [];
  for (let start = 0; start < samples.length; start += hopSamples) {
    const end = Math.min(samples.length, start + frameSamples);
    const frame = samples.slice(start, end);
    if (!frame.length) {
      continue;
    }
    const rmsValue = Math.sqrt(
      frame.reduce((sum, sample) => sum + sample * sample, 0) / frame.length,
    );
    let crossings = 0;
    for (let index = 1; index < frame.length; index += 1) {
      if (frame[index - 1] >= 0 !== frame[index] >= 0) {
        crossings += 1;
      }
    }
    frames.push({
      startSeconds: audioStartSeconds + start / sampleRate,
      endSeconds: audioStartSeconds + end / sampleRate,
      rms: rmsValue,
      zcr: crossings / Math.max(1, frame.length - 1),
    });
    if (end === samples.length) {
      break;
    }
  }
  return frames;
}

function detectSpeechSpans(
  frames: AcousticFrame[],
  threshold: number,
  minSpeechSeconds: number,
  mergeGapSeconds: number,
) {
  const spans: Array<{ startSeconds: number; endSeconds: number; score: number }> = [];
  let active: { startSeconds: number; endSeconds: number; score: number; count: number } | null =
    null;
  for (const frame of frames) {
    if (frame.rms >= threshold) {
      if (!active) {
        active = {
          startSeconds: frame.startSeconds,
          endSeconds: frame.endSeconds,
          score: frame.rms,
          count: 1,
        };
      } else {
        active.endSeconds = frame.endSeconds;
        active.score += frame.rms;
        active.count += 1;
      }
    } else if (active) {
      spans.push({
        startSeconds: active.startSeconds,
        endSeconds: active.endSeconds,
        score: active.score / active.count,
      });
      active = null;
    }
  }
  if (active) {
    spans.push({
      startSeconds: active.startSeconds,
      endSeconds: active.endSeconds,
      score: active.score / active.count,
    });
  }

  const merged: typeof spans = [];
  for (const span of spans) {
    const last = merged.at(-1);
    if (last && span.startSeconds - last.endSeconds <= mergeGapSeconds) {
      const firstDuration = last.endSeconds - last.startSeconds;
      const secondDuration = span.endSeconds - span.startSeconds;
      last.endSeconds = span.endSeconds;
      last.score =
        (last.score * firstDuration + span.score * secondDuration) /
        Math.max(0.001, firstDuration + secondDuration);
    } else {
      merged.push({ ...span });
    }
  }
  return merged.filter((span) => span.endSeconds - span.startSeconds >= minSpeechSeconds);
}

function detectAcousticOnsets(frames: AcousticFrame[]): AcousticOnset[] {
  const strengths = frames.map((frame, index) =>
    Math.max(0, frame.rms - (frames[index - 1]?.rms ?? frame.rms)),
  );
  const threshold = Math.max(0.03, median(strengths) + 1.5 * mad(strengths));
  const onsets: AcousticOnset[] = [];
  for (let index = 1; index + 1 < frames.length; index += 1) {
    const strength = strengths[index];
    if (
      strength < threshold ||
      strength < strengths[index - 1] ||
      strength < strengths[index + 1]
    ) {
      continue;
    }
    const timestampSeconds = frames[index].startSeconds;
    if (onsets.at(-1) && timestampSeconds - onsets[onsets.length - 1].timestampSeconds < 0.07) {
      continue;
    }
    onsets.push({ timestampSeconds, strength });
  }
  return onsets;
}

function detectAcousticBlocks(
  frames: AcousticFrame[],
  speechSpans: Array<{ startSeconds: number; endSeconds: number; score: number }>,
  onsets: AcousticOnset[],
  request: AnalyzeSpeechRequest,
  silenceThreshold: number,
): StutterEvent[] {
  const events: StutterEvent[] = [];
  for (let index = 0; index + 1 < speechSpans.length; index += 1) {
    const left = speechSpans[index];
    const right = speechSpans[index + 1];
    const duration = right.startSeconds - left.endSeconds;
    if (duration < 0.5 || duration > 1.25) {
      continue;
    }
    const gapFrames = frames.filter(
      (frame) => frame.startSeconds >= left.endSeconds && frame.endSeconds <= right.startSeconds,
    );
    if (gapFrames.some((frame) => frame.rms > silenceThreshold)) {
      continue;
    }
    const hasPause = request.pauses.some(
      (pause) =>
        overlapSeconds(pause.startSeconds, pause.endSeconds, left.endSeconds, right.startSeconds) >=
        0.1,
    );
    const followedByOnset = onsets.some(
      (onset) =>
        onset.timestampSeconds >= right.startSeconds &&
        onset.timestampSeconds <= right.startSeconds + 0.18,
    );
    let confidence = 0.62 + (followedByOnset ? 0.1 : 0) + (hasPause ? 0.1 : 0);
    confidence = Math.min(0.95, confidence);
    events.push(
      event(
        "block",
        left.endSeconds,
        right.startSeconds,
        nearestTextAfter(request.segments, right.startSeconds) ?? "pause",
        `${duration.toFixed(1)}s acoustic silent block before speech`,
        confidence,
        "acoustic",
        {
          silenceSeconds: duration,
          onsetCount: followedByOnset ? 1 : 0,
          energyRms: mean(gapFrames.map((frame) => frame.rms)),
          zeroCrossingRate: mean(gapFrames.map((frame) => frame.zcr)),
        },
      ),
    );
  }
  return events;
}

function detectAcousticProlongations(
  frames: AcousticFrame[],
  speechSpans: Array<{ startSeconds: number; endSeconds: number; score: number }>,
  onsets: AcousticOnset[],
  request: AnalyzeSpeechRequest,
): StutterEvent[] {
  const events: StutterEvent[] = [];
  for (const span of speechSpans) {
    const duration = span.endSeconds - span.startSeconds;
    if (duration < 0.45) {
      continue;
    }
    const spanOnsets = onsets.filter(
      (onset) =>
        onset.timestampSeconds >= span.startSeconds && onset.timestampSeconds <= span.endSeconds,
    );
    if (spanOnsets.length > 1) {
      continue;
    }
    const spanFrames = frames.filter(
      (frame) => frame.startSeconds >= span.startSeconds && frame.endSeconds <= span.endSeconds,
    );
    const zcrStability = 1 - Math.min(1, stddev(spanFrames.map((frame) => frame.zcr)) * 20);
    const transcriptSupport = request.segments
      .filter(
        (segment) =>
          segment.isFinal &&
          overlaps(span.startSeconds, span.endSeconds, segment.startSeconds, segment.endSeconds),
      )
      .some((segment) => /\p{L}*(\p{L})\1{3,}\p{L}*|(?:\p{L}-){2,}\p{L}/u.test(segment.text));
    let confidence =
      0.6 +
      (duration >= 0.7 ? 0.15 : 0) +
      (zcrStability >= 0.55 ? 0.1 : 0) +
      (transcriptSupport ? 0.1 : 0);
    confidence = Math.min(0.95, confidence);
    events.push(
      event(
        "prolongation",
        span.startSeconds,
        span.endSeconds,
        nearestTextAt(request.segments, span.startSeconds, span.endSeconds) ?? "voiced stretch",
        `${duration.toFixed(1)}s stable voiced stretch`,
        confidence,
        "acoustic",
        {
          energyRms: span.score,
          onsetCount: spanOnsets.length,
          onsetRate: spanOnsets.length / Math.max(0.001, duration),
          pitchMeanHz: null,
          pitchStability: zcrStability,
          zeroCrossingRate: mean(spanFrames.map((frame) => frame.zcr)),
        },
      ),
    );
  }
  return events;
}

function detectAcousticRepetitions(
  frames: AcousticFrame[],
  onsets: AcousticOnset[],
  request: AnalyzeSpeechRequest,
): StutterEvent[] {
  const events: StutterEvent[] = [];
  let index = 0;
  while (index < onsets.length) {
    let end = index + 1;
    while (
      end < onsets.length &&
      onsets[end].timestampSeconds - onsets[end - 1].timestampSeconds >= 0.08 &&
      onsets[end].timestampSeconds - onsets[end - 1].timestampSeconds <= 0.35 &&
      end - index < 5
    ) {
      end += 1;
    }
    const cluster = onsets.slice(index, end);
    if (cluster.length >= 2) {
      const startSeconds = Math.max(0, cluster[0].timestampSeconds - 0.04);
      const endSeconds = cluster[cluster.length - 1].timestampSeconds + 0.12;
      const duration = endSeconds - startSeconds;
      const intervals = cluster
        .slice(1)
        .map(
          (onset, clusterIndex) => onset.timestampSeconds - cluster[clusterIndex].timestampSeconds,
        );
      const regular = stddev(intervals) <= 0.08;
      const supportedByTranscript = request.segments.some(
        (segment) =>
          segment.isFinal &&
          overlaps(startSeconds, endSeconds, segment.startSeconds, segment.endSeconds) &&
          hasRepeatedTranscriptToken(segment.text),
      );
      let confidence = 0.58 + (supportedByTranscript ? 0.15 : 0) + (regular ? 0.1 : 0);
      if (mean(cluster.map((onset) => onset.strength)) >= 0.08) {
        confidence += 0.1;
      }
      events.push(
        event(
          supportedByTranscript ? "wordRepetition" : "soundRepetition",
          startSeconds,
          endSeconds,
          nearestTextAt(request.segments, startSeconds, endSeconds) ?? "repeated bursts",
          `${cluster.length} repeated onset bursts`,
          Math.min(0.95, confidence),
          "acoustic",
          {
            onsetCount: cluster.length,
            onsetRate: cluster.length / Math.max(0.001, duration),
            energyRms: mean(
              frames
                .filter((frame) =>
                  overlaps(frame.startSeconds, frame.endSeconds, startSeconds, endSeconds),
                )
                .map((frame) => frame.rms),
            ),
          },
        ),
      );
      index = end;
    } else {
      index += 1;
    }
  }
  return events;
}

function addFillerEvidence(
  acousticEvents: StutterEvent[],
  request: AnalyzeSpeechRequest,
  frames: AcousticFrame[],
  speechThreshold: number,
) {
  for (const segment of request.segments.filter((item) => item.isFinal)) {
    const words = segment.text.split(/\s+/).filter(Boolean);
    const step = Math.max(
      0.1,
      (segment.endSeconds - segment.startSeconds) / Math.max(1, words.length),
    );
    words.forEach((word, index) => {
      if (!isFiller(normalize(word))) {
        return;
      }
      const startSeconds = segment.startSeconds + step * index;
      const endSeconds = startSeconds + step;
      const overlapFrames = frames.filter((frame) =>
        overlaps(frame.startSeconds, frame.endSeconds, startSeconds, endSeconds),
      );
      const voiced = overlapFrames.some((frame) => frame.rms >= speechThreshold);
      if (voiced) {
        acousticEvents.push(
          event(
            "filler",
            startSeconds,
            endSeconds,
            word,
            "Voiced filler evidence",
            0.56,
            "acoustic",
            {
              energyRms: mean(overlapFrames.map((frame) => frame.rms)),
              zeroCrossingRate: mean(overlapFrames.map((frame) => frame.zcr)),
            },
          ),
        );
      }
    });
  }
}

export function fuseEvents(transcriptEvents: StutterEvent[], acousticEvents: StutterEvent[]) {
  const usedAcoustic = new Set<number>();
  const fused: StutterEvent[] = transcriptEvents.map((textEvent) => {
    const acousticIndex = acousticEvents.findIndex(
      (candidate, index) =>
        !usedAcoustic.has(index) &&
        candidate.kind === textEvent.kind &&
        overlapSeconds(
          candidate.startSeconds,
          candidate.endSeconds,
          textEvent.startSeconds,
          textEvent.endSeconds,
        ) >= 0.1,
    );
    if (acousticIndex < 0) {
      return { ...textEvent, source: textEvent.source ?? "transcript" };
    }
    usedAcoustic.add(acousticIndex);
    const acoustic = acousticEvents[acousticIndex];
    return {
      ...textEvent,
      startSeconds: Math.min(textEvent.startSeconds, acoustic.startSeconds),
      endSeconds: Math.max(textEvent.endSeconds, acoustic.endSeconds),
      detail: `${textEvent.detail}; ${acoustic.detail}`,
      confidence: Math.min(0.98, Math.max(textEvent.confidence, acoustic.confidence) + 0.08),
      source: "fused" as const,
      acousticEvidence: acoustic.acousticEvidence,
    };
  });

  for (const [index, acoustic] of acousticEvents.entries()) {
    if (usedAcoustic.has(index) || !passesAcousticThreshold(acoustic)) {
      continue;
    }
    fused.push(acoustic);
  }

  fused.sort((left, right) => left.startSeconds - right.startSeconds);
  return fused.filter((item, index, list) => !isNearDuplicate(list[index - 1], item));
}

function passesAcousticThreshold(eventItem: StutterEvent) {
  if (eventItem.kind === "soundRepetition") {
    return eventItem.confidence >= 0.68;
  }
  if (eventItem.kind === "block" || eventItem.kind === "prolongation") {
    return eventItem.confidence >= 0.6;
  }
  return eventItem.confidence >= 0.55;
}

function nearestTextAfter(segments: TranscriptSegment[], seconds: number) {
  return segments
    .filter((segment) => segment.isFinal && segment.startSeconds >= seconds)
    .sort((left, right) => left.startSeconds - right.startSeconds)[0]?.text;
}

function nearestTextAt(segments: TranscriptSegment[], startSeconds: number, endSeconds: number) {
  return segments.find(
    (segment) =>
      segment.isFinal &&
      overlaps(startSeconds, endSeconds, segment.startSeconds, segment.endSeconds),
  )?.text;
}

function hasRepeatedTranscriptToken(text: string) {
  const words = text.split(/\s+/).map(normalize).filter(Boolean);
  return words.some((word, index) => index > 0 && word === words[index - 1]);
}

function overlapSeconds(leftStart: number, leftEnd: number, rightStart: number, rightEnd: number) {
  return Math.max(0, Math.min(leftEnd, rightEnd) - Math.max(leftStart, rightStart));
}

function percentile(values: number[], quantile: number) {
  if (!values.length) {
    return 0;
  }
  const sorted = [...values].sort((left, right) => left - right);
  const index = Math.min(sorted.length - 1, Math.max(0, Math.floor(quantile * sorted.length)));
  return sorted[index];
}

function median(values: number[]) {
  return percentile(values, 0.5);
}

function mad(values: number[]) {
  const center = median(values);
  return median(values.map((value) => Math.abs(value - center)));
}

function mean(values: number[]) {
  return values.length ? values.reduce((sum, value) => sum + value, 0) / values.length : 0;
}

function stddev(values: number[]) {
  if (values.length < 2) {
    return 0;
  }
  const center = mean(values);
  return Math.sqrt(mean(values.map((value) => (value - center) ** 2)));
}
