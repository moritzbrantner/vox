// Voiceprints and the reduced (non-native) speaker matching.
export type Voiceprint = {
  embedding: number[];
  sampleRate: number;
  sampleCount: number;
};

export type SpeakerProfile = {
  id: string;
  label: string;
  embeddings: number[][];
  sampleRate: number;
  sampleCount: number;
};

export type SpeakerMatch = {
  speakerId: string;
  label: string;
  score: number;
};

export type SpeakerIdentification = {
  bestMatch?: SpeakerMatch | null;
  matches: SpeakerMatch[];
  isMatch: boolean;
};

function fallbackEmbedding(samples: number[]) {
  const bands = 20;
  const values = Array.from({ length: bands }, () => 0);
  const stride = Math.max(1, Math.floor(samples.length / bands));
  for (let index = 0; index < bands; index += 1) {
    const chunk = samples.slice(index * stride, (index + 1) * stride);
    values[index] = Math.sqrt(
      chunk.reduce((sum, sample) => sum + sample * sample, 0) / Math.max(1, chunk.length),
    );
  }
  const norm = Math.hypot(...values) || 1;
  return values.map((value) => value / norm);
}

function cosine(left: number[], right: number[]) {
  const size = Math.min(left.length, right.length);
  let sum = 0;
  for (let index = 0; index < size; index += 1) {
    sum += left[index] * right[index];
  }
  return sum;
}

/** Matches below this cosine similarity are not reported. */
export const SPEAKER_MATCH_THRESHOLD = 0.82;
export const SPEAKER_MATCH_LIMIT = 3;

export function fallbackSpeakerProfile(request: {
  id?: string;
  label: string;
  samples: number[];
  sampleRate: number;
}): SpeakerProfile {
  return {
    id: request.id ?? crypto.randomUUID(),
    label: request.label,
    embeddings: [fallbackEmbedding(request.samples)],
    sampleRate: request.sampleRate,
    sampleCount: request.samples.length,
  };
}

export function fallbackIdentifySpeaker(request: {
  samples: number[];
  speakers: SpeakerProfile[];
  threshold?: number;
  maxResults?: number;
}): SpeakerIdentification {
  const current = fallbackEmbedding(request.samples);
  const threshold = request.threshold ?? SPEAKER_MATCH_THRESHOLD;
  const matches = request.speakers
    .map((speaker) => ({
      speakerId: speaker.id,
      label: speaker.label,
      score: Math.max(...speaker.embeddings.map((embedding) => cosine(current, embedding))),
    }))
    .filter((match) => match.score >= threshold)
    .sort((left, right) => right.score - left.score)
    .slice(0, request.maxResults ?? SPEAKER_MATCH_LIMIT);
  return { bestMatch: matches[0], matches, isMatch: Boolean(matches[0]) };
}
