import { describe, expect, it } from "vitest";
import { CaptureSamples } from "./captureSamples";

function ramp(start: number, length: number) {
  return Float32Array.from({ length }, (_, index) => start + index);
}

describe("CaptureSamples", () => {
  it("slices like the array it replaces, also across storage blocks", () => {
    const samples = new CaptureSamples();
    const reference: number[] = [];
    for (let length = 0; reference.length < 200_000; length += 1_777) {
      const chunk = ramp(reference.length, length);
      samples.append(chunk);
      for (const sample of chunk) reference.push(sample);
    }

    expect(samples.length).toBe(reference.length);
    for (const [start, end] of [
      [0, undefined],
      [65_530, 65_545],
      [60_000, 140_000],
      [-96_000, undefined],
      [-10, -3],
      [500, 100],
      [199_000, 9_999_999],
    ] as const) {
      expect(samples.slice(start, end)).toEqual(reference.slice(start, end));
    }
  });

  it("keeps a rolling window of the newest samples", () => {
    const samples = new CaptureSamples();
    for (let start = 0; start < 400_000; start += 10_000) {
      samples.append(ramp(start, 10_000));
      samples.keepLast(100_000);
    }
    expect(samples.length).toBe(100_000);
    expect(samples.slice(0, 2)).toEqual([300_000, 300_001]);
    expect(samples.slice(-1)).toEqual([399_999]);
  });

  it("takes a snapshot that later samples do not change", () => {
    const samples = new CaptureSamples();
    samples.append(ramp(0, 5));
    const snapshot = samples.snapshot();
    samples.append(ramp(5, 5));
    snapshot.append(ramp(100, 1));
    expect(snapshot.slice()).toEqual([0, 1, 2, 3, 4, 100]);
    expect(samples.slice()).toEqual([0, 1, 2, 3, 4, 5, 6, 7, 8, 9]);
  });

  it("holds more samples than a plain array can", () => {
    // V8 allows 2^27 - 1 numbers in an array: 46 minutes at 48 kHz.
    const limit = 2 ** 27;
    const samples = new CaptureSamples();
    const chunk = new Float32Array(2 ** 22);
    while (samples.length <= limit) samples.append(chunk);
    samples.append(Float32Array.of(0.5));
    expect(samples.length).toBeGreaterThan(limit);
    expect(samples.slice(-2)).toEqual([0, 0.5]);
  });
});
