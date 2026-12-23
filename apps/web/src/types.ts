// Types only the web app uses; speech, analysis and transcription types come from
// @stutter-tracker/shared.
import type { SessionRecord } from "@stutter-tracker/shared";

export type TranscriptionChunkStats = {
  queued: number;
  processing: number;
  completed: number;
  failed: number;
  lastMessage: string;
};

export type TranscriptionChunkStatus = "queued" | "processing" | "completed" | "failed";

export type TranscriptionChunkRecord = {
  id: number;
  startSeconds: number;
  endSeconds: number;
  durationSeconds: number;
  status: TranscriptionChunkStatus;
  transcript: string;
  segmentCount: number;
  error?: string;
};

export type TranscriptionChunkSummary = Record<TranscriptionChunkStatus, number> & {
  total: number;
};

/** Saved sessions use the canonical product record shared with the other apps. */
export type SavedSession = SessionRecord;

export type IntentPredictionReason =
  | "currentContext"
  | "block"
  | "filler"
  | "repetition"
  | "prolongation";

export type IntentWordPrediction = {
  token: string;
  count: number;
  probability: number;
  phrase: string;
};

export type SpeakerIntentPrediction = {
  id: string;
  reason: IntentPredictionReason;
  contextText: string;
  triggerText?: string | null;
  startSeconds?: number | null;
  endSeconds?: number | null;
  speakerId?: string | null;
  speakerLabel?: string | null;
  confidence: number;
  suggestions: IntentWordPrediction[];
};

export type SpeechCorpusAnalysis = {
  stats: SpeechCorpusStats;
  text: CorpusTextStats;
  readability: CorpusReadability;
  linguistic: CorpusLinguisticSummary;
  topTerms: CorpusTerm[];
  keywords: CorpusKeyword[];
  summary: string[];
  speakers: SpeakerCorpusSummary[];
};

export type SpeechCorpusStats = {
  sessions: number;
  documents: number;
  speakers: number;
  totalDurationSeconds: number;
  totalTerms: number;
  uniqueTerms: number;
  averageTermsPerDocument: number;
  wordCount: number;
  stutterCount: number;
  stuttersPerMinute: number;
  lexicalDiversity: number;
  /** Sessions whose capture quality is unknown; left out of the event totals. */
  withheldSessions: number;
};

export type CorpusTextStats = {
  bytes: number;
  chars: number;
  words: number;
  lines: number;
  sentences: number;
  uniqueTerms: number;
};

export type CorpusReadability = {
  sentenceCount: number;
  wordCount: number;
  averageSentenceWords: number;
  averageWordChars: number;
};

export type CorpusLinguisticSummary = {
  language?: string | null;
  languageConfidence?: number | null;
  tokenCount: number;
  sentenceCount: number;
  lemmaCount: number;
  entityCount: number;
  entities: string[];
  topics: string[];
  register: string;
  disfluencyMarkers: number;
  questionCount: number;
  exclamationCount: number;
};

export type CorpusTerm = {
  term: string;
  collectionCount: number;
  documentCount: number;
  collectionFrequency: number;
};

export type CorpusKeyword = {
  text: string;
  score: number;
  count: number;
};

export type SpeakerCorpusSummary = {
  speakerId?: string | null;
  speakerLabel: string;
  documents: number;
  wordCount: number;
  durationSeconds: number;
  stutterCount: number;
  lexicalDiversity: number;
  topTerms: CorpusTerm[];
  keywords: CorpusKeyword[];
};
