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

export function fallbackEmbedding(samples: number[]) {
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

export function cosine(left: number[], right: number[]) {
  const size = Math.min(left.length, right.length);
  let sum = 0;
  for (let index = 0; index < size; index += 1) {
    sum += left[index] * right[index];
  }
  return sum;
}
