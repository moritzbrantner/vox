/** What reading captured samples needs; plain `number[]` satisfies it too. */
export type SampleSource = {
  readonly length: number;
  slice(start?: number, end?: number): number[];
};

const BLOCK_SAMPLES = 65_536;

/**
 * The PCM of a capture, appended chunk by chunk. A plain array cannot hold a long recording: V8
 * limits it to 2^27 - 1 numbers, which is 46 minutes at 48 kHz, and throws on every push after that.
 */
export class CaptureSamples implements SampleSource {
  private blocks: Float32Array[] = [];
  /** Samples at the start of the first block that are no longer kept. */
  private dropped = 0;
  private stored = 0;

  get length() {
    return this.stored - this.dropped;
  }

  append(chunk: Float32Array) {
    let read = 0;
    while (read < chunk.length) {
      const used = this.stored % BLOCK_SAMPLES;
      if (used === 0) this.blocks.push(new Float32Array(BLOCK_SAMPLES));
      const count = Math.min(chunk.length - read, BLOCK_SAMPLES - used);
      this.blocks[this.blocks.length - 1].set(chunk.subarray(read, read + count), used);
      read += count;
      this.stored += count;
    }
  }

  /** Drops the oldest samples beyond the last `count`. */
  keepLast(count: number) {
    if (this.length <= count) return;
    this.dropped = this.stored - count;
    const unused = Math.floor(this.dropped / BLOCK_SAMPLES);
    if (unused > 0) {
      this.blocks.splice(0, unused);
      this.dropped -= unused * BLOCK_SAMPLES;
      this.stored -= unused * BLOCK_SAMPLES;
    }
  }

  /** The samples from `start` to `end`, with the meaning of `Array.prototype.slice`. */
  slice(start = 0, end = this.length): number[] {
    return Array.from(this.toFloat32Array(start, end));
  }

  toFloat32Array(start = 0, end = this.length): Float32Array<ArrayBuffer> {
    const from = this.position(start);
    const to = Math.max(from, this.position(end));
    const result = new Float32Array(to - from);
    let written = 0;
    while (written < result.length) {
      const at = from + written;
      const offset = at % BLOCK_SAMPLES;
      const count = Math.min(result.length - written, BLOCK_SAMPLES - offset);
      const block = this.blocks[Math.floor(at / BLOCK_SAMPLES)];
      result.set(block.subarray(offset, offset + count), written);
      written += count;
    }
    return result;
  }

  /** The samples captured so far; later appends to either side do not reach the other. */
  snapshot(): CaptureSamples {
    const copy = new CaptureSamples();
    copy.blocks = this.blocks.slice();
    copy.dropped = this.dropped;
    copy.stored = this.stored;
    if (copy.blocks.length > 0) {
      copy.blocks[copy.blocks.length - 1] = copy.blocks[copy.blocks.length - 1].slice();
    }
    return copy;
  }

  /** Block position of a slice bound. */
  private position(bound: number) {
    const index = Math.trunc(bound);
    const clamped = index < 0 ? Math.max(0, this.length + index) : Math.min(index, this.length);
    return this.dropped + clamped;
  }
}
