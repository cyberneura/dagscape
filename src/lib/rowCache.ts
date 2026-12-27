import { api, type Row } from "./api";

const CHUNK = 256;
// Drop unused chunks so that scrolling through 100k rows does not pile the whole history up in the
// WebView
const MAX_CHUNKS = 48;

/// Fetches rows over IPC in chunks and caches them. The view only has to ensure the visible range.
export class RowCache {
  private chunks = new Map<number, Row[]>();
  private pending = new Map<number, Promise<void>>();
  private lastUsed = new Map<number, number>();
  private clock = 0;
  private paused: Promise<void> | null = null;
  private retired = false;

  constructor(readonly total: number) {}

  get(index: number): Row | undefined {
    if (index < 0 || index >= this.total) return undefined;
    const c = Math.floor(index / CHUNK);
    const chunk = this.chunks.get(c);
    if (chunk) this.lastUsed.set(c, ++this.clock);
    return chunk?.[index % CHUNK];
  }

  /// Holds back fetches while a reload replaces the rows on the Rust side: an index asked for then
  /// would be answered from the new graph. Rows already here stay readable. Returns the function
  /// that lets the fetches go on.
  pause(): () => void {
    let resume = () => {};
    this.paused = new Promise((resolve) => (resume = resolve));
    return () => {
      this.paused = null;
      resume();
    };
  }

  /// Resolves once the fetches started so far have been answered.
  async settled(): Promise<void> {
    await Promise.allSettled([...this.pending.values()]);
  }

  /// The rows have been replaced; fetches still held back are dropped.
  retire(): void {
    this.retired = true;
  }

  private async fetch(c: number): Promise<void> {
    if (this.paused) await this.paused;
    if (this.retired) return;
    this.chunks.set(c, await api.getRows(c * CHUNK, (c + 1) * CHUNK));
  }

  /// Makes [start, end) available. Fetches nothing if it is already there.
  async ensure(start: number, end: number): Promise<void> {
    start = Math.max(0, start);
    end = Math.min(this.total, end);
    if (start >= end) return;
    const waits: Promise<void>[] = [];
    for (let c = Math.floor(start / CHUNK); c <= Math.floor((end - 1) / CHUNK); c++) {
      if (this.chunks.has(c)) continue;
      let p = this.pending.get(c);
      if (!p) {
        p = this.fetch(c).finally(() => {
          this.pending.delete(c);
        });
        this.pending.set(c, p);
      }
      waits.push(p);
    }
    await Promise.all(waits);
    this.evict(Math.floor(start / CHUNK), Math.floor((end - 1) / CHUNK));
  }

  /// Drops chunks outside [keepFrom, keepTo], least recently read first
  private evict(keepFrom: number, keepTo: number): void {
    if (this.chunks.size <= MAX_CHUNKS) return;
    const candidates = [...this.chunks.keys()]
      .filter((c) => c < keepFrom || c > keepTo)
      .sort((a, b) => (this.lastUsed.get(a) ?? 0) - (this.lastUsed.get(b) ?? 0));
    for (const c of candidates) {
      if (this.chunks.size <= MAX_CHUNKS) break;
      this.chunks.delete(c);
      this.lastUsed.delete(c);
    }
  }
}
