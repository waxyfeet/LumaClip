// Times and sizes as the window shows them.

/** A length or a place in a clip: "0:48", "2:00", "1:02:05". Never rounded up. */
export function clock(ms: number): string {
  const secs = Math.floor(Math.max(0, ms) / 1000);
  const two = (n: number) => String(n).padStart(2, "0");
  const [h, m, s] = [Math.floor(secs / 3600), Math.floor(secs / 60) % 60, secs % 60];
  return h > 0 ? `${h}:${two(m)}:${two(s)}` : `${m}:${two(s)}`;
}

/** The same with tenths of a second, for cutting: "0:14.2". */
export const fineClock = (ms: number): string =>
  `${clock(ms)}.${Math.floor((Math.max(0, ms) % 1000) / 100)}`;

/** "1 clip", "3 clips". */
export const count = (n: number, one: string, many = `${one}s`): string =>
  `${n.toLocaleString("en")} ${n === 1 ? one : many}`;

/** For "about 40": 7, 40, 250. Exact while it is few. */
export function about(n: number): number {
  const step = n < 10 ? 1 : n < 100 ? 5 : 50;
  return Math.max(step, Math.round(n / step) * step);
}

export function formatBytes(bytes: number): string {
  if (bytes >= 1024 ** 3) return `${(bytes / 1024 ** 3).toFixed(2)} GB`;
  if (bytes >= 1024 ** 2) return `${(bytes / 1024 ** 2).toFixed(1)} MB`;
  if (bytes >= 1024) return `${(bytes / 1024).toFixed(0)} KB`;
  return `${bytes} B`;
}
