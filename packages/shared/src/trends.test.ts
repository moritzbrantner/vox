import { describe, expect, test } from "bun:test";

import { MIN_SESSIONS_PER_TREND_HALF, summarizeTrend, trendEvidence } from "./trends";

describe("multi-session trends", () => {
  test("too few sessions with a value is insufficient data, and missing values are counted", () => {
    const trend = summarizeTrend([4, null, 3, 2, null, 1, null], "lower");
    expect(trend).toMatchObject({
      sampleSize: 4,
      missing: 3,
      verdict: "insufficientData",
      interval: null,
    });
    // Zero speech still counts as a sample; an empty history has none.
    expect(summarizeTrend([], "higher")).toMatchObject({ sampleSize: 0, missing: 0 });
    expect(summarizeTrend([null, null], "higher").verdict).toBe("insufficientData");
    expect(MIN_SESSIONS_PER_TREND_HALF).toBe(3);
  });

  test("a consistent change is better or worse by direction, with its interval", () => {
    const falling = summarizeTrend([6, 6.5, 5.5, 2, 2.5, 1.5], "lower");
    expect(falling).toMatchObject({
      sampleSize: 6,
      halfSize: 3,
      earlierMean: 6,
      laterMean: 2,
      difference: -4,
      verdict: "better",
    });
    expect(falling.interval![1]).toBeLessThan(0);
    expect(summarizeTrend([6, 6.5, 5.5, 2, 2.5, 1.5], "higher").verdict).toBe("worse");
  });

  test("a noisy change whose interval includes zero is no clear change", () => {
    const noisy = summarizeTrend([1, 9, 5, 2, 8, 3], "lower");
    expect(noisy.verdict).toBe("noClearChange");
    expect(noisy.interval![0]).toBeLessThan(0);
    expect(noisy.interval![1]).toBeGreaterThan(0);
  });

  test("an odd sample leaves the middle session out and halves stay equal", () => {
    const trend = summarizeTrend([1, 1, 1, 50, 3, 3, 3], "higher");
    expect(trend).toMatchObject({ halfSize: 3, earlierMean: 1, laterMean: 3, verdict: "better" });
    expect(trend.interval).toEqual([2, 2]);
  });

  test("fewer events with much less speech or more effort is mixed evidence", () => {
    const fewerEvents = summarizeTrend([6, 6.5, 5.5, 2, 2.5, 1.5], "lower");
    const lessSpeech = summarizeTrend([60, 62, 58, 20, 22, 18], "higher");
    const sameSpeech = summarizeTrend([60, 62, 58, 59, 61, 60], "higher");
    const moreEffort = summarizeTrend([2, 3, 2, 7, 8, 7], "lower");
    const unrated = summarizeTrend([null, null, null, null, null, null], "lower");
    expect(
      trendEvidence({ eventRate: fewerEvents, speakingSeconds: lessSpeech, effort: unrated }),
    ).toEqual({ mixed: true, reasons: ["the later sessions have much less speech"] });
    expect(
      trendEvidence({ eventRate: fewerEvents, speakingSeconds: sameSpeech, effort: moreEffort })
        .reasons,
    ).toEqual(["speaking was rated as more effortful in the later sessions"]);
    expect(
      trendEvidence({ eventRate: fewerEvents, speakingSeconds: sameSpeech, effort: unrated }).mixed,
    ).toBe(false);
    // Missing self-ratings and too few sessions never turn into evidence either way.
    const short = summarizeTrend([6, 2], "lower");
    expect(
      trendEvidence({ eventRate: short, speakingSeconds: lessSpeech, effort: moreEffort }).mixed,
    ).toBe(false);
  });
});
