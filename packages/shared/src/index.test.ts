import { describe, expect, test } from "bun:test";

import { emptyReport, fallbackAnalyze } from "./index";

describe("emptyReport", () => {
  test("returns the neutral product report", () => {
    const report = emptyReport();

    expect(report).toMatchObject({
      totalDurationSeconds: 0,
      wordCount: 0,
      stutterCount: 0,
      stuttersPerMinute: 0,
      severity: "none",
      chunks: [],
      events: [],
      byKind: {},
    });
    expect(report.speechStats.fluencyPercentage).toBe(100);
    expect(report.blockerStats.blockCount).toBe(0);
  });
});

describe("fallbackAnalyze", () => {
  test("uses finalized transcript segments and pauses only", () => {
    const report = fallbackAnalyze({
      segments: [
        {
          text: "I I speak",
          startSeconds: 0,
          endSeconds: 3,
          isFinal: true,
        },
        {
          text: "ignored ignored",
          startSeconds: 3,
          endSeconds: 8,
          isFinal: false,
        },
      ],
      pauses: [
        {
          startSeconds: 3,
          endSeconds: 4,
          afterText: "speak",
        },
      ],
    });

    expect(report.totalDurationSeconds).toBe(4);
    expect(report.wordCount).toBe(3);
    expect(report.chunks).toHaveLength(1);
    expect(report.byKind.wordRepetition).toBe(1);
    expect(report.byKind.block).toBe(1);
    expect(report.events.some((event) => event.text.includes("ignored"))).toBe(false);
  });
});

describe("audio of the end of a long session", () => {
  // Two tones with a 0.8 s silence between them.
  const samples = Array.from({ length: 16_000 * 2.8 }, (_, index) =>
    index < 16_000 || index >= 16_000 * 1.8 ? 0.4 * Math.sin(index / 5) : 0,
  );
  const analyzeAt = (start: number) =>
    fallbackAnalyze({
      segments: [
        { text: "opening words", startSeconds: 0, endSeconds: 0.9, isFinal: true },
        { text: "before", startSeconds: start, endSeconds: start + 1, isFinal: true },
        { text: "after", startSeconds: start + 1.8, endSeconds: start + 2.8, isFinal: true },
      ],
      pauses: [],
      samples,
      sampleRate: 16_000,
      audioStartSeconds: start,
    });

  test("times acoustic events on the session clock", () => {
    const held = analyzeAt(100).events.filter(
      (event) => event.source === "acoustic" && event.kind === "prolongation",
    );
    expect(held.map((event) => event.text)).toEqual(["before", "after"]);
    expect(held[0].startSeconds).toBeCloseTo(100, 1);
    expect(held[1].startSeconds).toBeCloseTo(101.8, 1);
    expect(held[1].endSeconds).toBeCloseTo(102.8, 1);
  });

  test("counts the time before the analyzed audio in the session duration", () => {
    const report = fallbackAnalyze({
      segments: [],
      pauses: [],
      samples,
      sampleRate: 16_000,
      audioStartSeconds: 100,
    });
    expect(report.totalDurationSeconds).toBeCloseTo(102.8, 5);
  });
});
