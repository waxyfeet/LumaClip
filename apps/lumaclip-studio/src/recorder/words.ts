// What the panel behind the status light says about the recorder's figures. Only what is
// known: a figure that is missing leaves its part of the sentence out.
import type { ClipRecord, RecorderReport, SessionGap, StorageOutlook } from "../types";
import { playedAt } from "../utils/clips";
import { timeOfDay } from "../utils/evenings";
import { about, clock, count, formatBytes } from "../utils/format";

/** "48 seconds", "31 minutes", "1 hour 12 minutes" */
export function howLong(secs: number): string {
  const minutes = Math.floor(secs / 60);
  if (minutes < 1) return count(Math.floor(secs), "second");
  const hours = Math.floor(minutes / 60);
  const rest = count(minutes % 60, "minute");
  if (hours === 0) return rest;
  return minutes % 60 === 0 ? count(hours, "hour") : `${count(hours, "hour")} ${rest}`;
}

const lengthOf = (gap: SessionGap) => Math.max(0, Date.parse(gap.to) - Date.parse(gap.from));

/** What was left out and why: a line, and every single time for whoever wants to know. */
export function leftOut(gaps: readonly SessionGap[]): { line: string; all: string } | null {
  if (gaps.length === 0) return null;
  const reasons = [...new Set(gaps.map((g) => g.reason))];
  const why = reasons.length > 2 ? `${reasons.slice(0, 2).join(", ")} and more` : reasons.join(", ");
  const total = clock(gaps.reduce((sum, g) => sum + lengthOf(g), 0));
  const each = gaps.map((g) => `${timeOfDay(new Date(g.from))}, ${clock(lengthOf(g))}: ${g.reason}`);
  return { line: `Left out: ${total}, ${why}`, all: each.join("\n") };
}

/** The game since it started, as parts of a bar: 0 to 1 from its left end. */
export function sinceBar(
  report: Pick<RecorderReport, "game" | "since_ms" | "recorded_secs" | "gaps">,
  clips: readonly ClipRecord[],
  /** Null: the game has closed, and the bar ends with it. */
  nowMs: number | null
): { gaps: { from: number; to: number }[]; saved: number[] } {
  const start = report.since_ms ?? 0;
  const gone = report.gaps.reduce((sum, g) => sum + lengthOf(g), 0);
  const whole = Math.max(1, nowMs === null ? report.recorded_secs * 1000 + gone : nowMs - start);
  const place = (ms: number) => Math.min(1, Math.max(0, (ms - start) / whole));
  return {
    gaps: report.gaps.map((g) => ({ from: place(Date.parse(g.from)), to: place(Date.parse(g.to)) })),
    saved: clips
      .filter((c) => c.game_name === report.game && (c.origin === "replay" || c.origin === "recording"))
      .map((c) => playedAt(c).getTime())
      .filter((ms) => ms >= start && ms <= start + whole)
      .map(place),
  };
}

/** "Drive D:, room for about 40 more clips" */
export function storageLine(outlook: StorageOutlook): string {
  const drive = `Drive ${outlook.drive.replace(/\\+$/, "")}`;
  if (outlook.cap_bytes > 0 && outlook.room_for !== null) {
    return outlook.room_for > 0
      ? `${drive}, room for about ${count(about(outlook.room_for), "more clip")}`
      : `${drive}, full: the oldest clip without a star makes room for each new one`;
  }
  return outlook.drive_free_bytes === null ? drive : `${drive}, ${formatBytes(outlook.drive_free_bytes)} free`;
}

/** "Processor 0.4 %, video memory 236 MB, 6.61 GB written since 23:09" */
export function usesLine(
  report: Pick<RecorderReport, "processor_percent" | "video_memory_mb" | "written_bytes" | "since_ms">
): string {
  const parts = [
    report.processor_percent !== null && `processor ${percent(report.processor_percent)}`,
    report.video_memory_mb !== null && `video memory ${Math.round(report.video_memory_mb)} MB`,
    report.written_bytes > 0 &&
      `${formatBytes(report.written_bytes)} written${
        report.since_ms === null ? "" : ` since ${timeOfDay(new Date(report.since_ms))}`
      }`,
  ].filter((p) => p !== false);
  const line = parts.join(", ");
  return line.charAt(0).toUpperCase() + line.slice(1);
}

const percent = (value: number) => `${value < 10 ? value.toFixed(1) : Math.round(value)} %`;

/** One late frame in a thousand is not worth a word. */
const LATE_FROM = 1 / 1000;

export function lateLine({ late_frames, frames }: Pick<RecorderReport, "late_frames" | "frames">): string | null {
  if (frames <= 0 || late_frames / frames <= LATE_FROM) return null;
  const share = percent((late_frames / frames) * 100);
  return `${share} of the frames came late: the graphics card was busy with the game`;
}

/** Below this nobody hears anything. */
const QUIET_DB = -60;

/** How loud a sound track is right now, 0 to 1. */
export const loudness = (peakDb: number): number => Math.min(1, Math.max(0, 1 - peakDb / QUIET_DB));

/** The proof cannot be longer than what there is. */
export const proofSecs = (readySecs: number): number => Math.min(10, Math.floor(readySecs));
