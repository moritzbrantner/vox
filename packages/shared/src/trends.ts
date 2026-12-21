// Trends over many sessions of one comparable group, with their sample size, missingness and
// uncertainty. The earlier half of the sessions is compared with the later half; a change whose
// approximate 95% interval includes zero is "no clear change", and too few sessions is
// "insufficient data". Missing values are counted, never filled in or read as success.
import { COMPARABLE_SPEECH_RATIO } from "./comparison";

/** Each half of a trend needs at least this many sessions with a value. */
export const MIN_SESSIONS_PER_TREND_HALF = 3;

export type TrendVerdict = "insufficientData" | "noClearChange" | "better" | "worse";

export type TrendSummary = {
  /** Sessions with a value. */
  sampleSize: number;
  /** Sessions without one (not measured, not answered). */
  missing: number;
  /** Sessions in each compared half; with an odd sample the middle session is left out. */
  halfSize: number;
  earlierMean: number | null;
  laterMean: number | null;
  /** Later mean minus earlier mean. */
  difference: number | null;
  /** Approximate 95% interval of `difference` (Welch, conservative degrees of freedom). */
  interval: [number, number] | null;
  verdict: TrendVerdict;
};

/** `values` in time order, oldest first; null where a session has no value. */
export function summarizeTrend(
  values: Array<number | null>,
  betterDirection: "higher" | "lower",
): TrendSummary {
  const present = values.filter(
    (value): value is number => typeof value === "number" && Number.isFinite(value),
  );
  const halfSize = Math.floor(present.length / 2);
  const base = { sampleSize: present.length, missing: values.length - present.length, halfSize };
  if (halfSize < MIN_SESSIONS_PER_TREND_HALF) {
    return {
      ...base,
      earlierMean: null,
      laterMean: null,
      difference: null,
      interval: null,
      verdict: "insufficientData",
    };
  }
  const earlier = present.slice(0, halfSize);
  const later = present.slice(present.length - halfSize);
  const earlierMean = mean(earlier);
  const laterMean = mean(later);
  const difference = laterMean - earlierMean;
  const standardError = Math.sqrt(variance(earlier) / halfSize + variance(later) / halfSize);
  const margin = tCritical(halfSize - 1) * standardError;
  const interval: [number, number] = [round(difference - margin), round(difference + margin)];
  const clear = interval[0] > 0 || interval[1] < 0;
  const improved = betterDirection === "higher" ? difference > 0 : difference < 0;
  return {
    ...base,
    earlierMean: round(earlierMean),
    laterMean: round(laterMean),
    difference: round(difference),
    interval,
    verdict: clear ? (improved ? "better" : "worse") : "noClearChange",
  };
}

export type TrendEvidence = {
  /** A better event rate that comes with less speech or more reported effort. */
  mixed: boolean;
  reasons: string[];
};

/**
 * Reads an event-rate trend together with speech amount and reported effort: fewer events while
 * speaking much less, or while reporting more effort, is mixed evidence, not an improvement.
 */
export function trendEvidence(trends: {
  eventRate: TrendSummary;
  speakingSeconds: TrendSummary;
  effort: TrendSummary;
}): TrendEvidence {
  const reasons: string[] = [];
  if (trends.eventRate.verdict === "better") {
    const { earlierMean, laterMean } = trends.speakingSeconds;
    if (
      earlierMean !== null &&
      laterMean !== null &&
      laterMean < earlierMean * COMPARABLE_SPEECH_RATIO
    ) {
      reasons.push("the later sessions have much less speech");
    }
    if (trends.effort.verdict === "worse") {
      reasons.push("speaking was rated as more effortful in the later sessions");
    }
  }
  return { mixed: reasons.length > 0, reasons };
}

/** Two-sided 95% t quantiles; a degree count between entries uses the smaller (wider) one. */
const T_95: Array<[number, number]> = [
  [1, 12.71],
  [2, 4.3],
  [3, 3.18],
  [4, 2.78],
  [5, 2.57],
  [6, 2.45],
  [7, 2.36],
  [8, 2.31],
  [9, 2.26],
  [10, 2.23],
  [15, 2.13],
  [20, 2.09],
  [30, 2.04],
  [60, 2.0],
];

function tCritical(degrees: number) {
  let value = T_95[0][1];
  for (const [df, quantile] of T_95) {
    if (df <= degrees) value = quantile;
  }
  return degrees > 120 ? 1.96 : value;
}

function mean(values: number[]) {
  return values.reduce((sum, value) => sum + value, 0) / values.length;
}

function variance(values: number[]) {
  const average = mean(values);
  return values.reduce((sum, value) => sum + (value - average) ** 2, 0) / (values.length - 1);
}

function round(value: number) {
  return Math.round(value * 100) / 100;
}
