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

  constructor(readonly total: number) {}

  get(index: number): Row | undefined {
    if (index < 0 || index >= this.total) return undefined;
    const c = Math.floor(index / CHUNK);
    const chunk = this.chunks.get(c);
    if (chunk) this.lastUsed.set(c, ++this.clock);
    return chunk?.[index % CHUNK];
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
        p = api
          .getRows(c * CHUNK, (c + 1) * CHUNK)
          .then((rows) => {
            this.chunks.set(c, rows);
          })
          .finally(() => {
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
