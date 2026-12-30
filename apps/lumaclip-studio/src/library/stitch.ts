// Pure helpers for the Stitch clips dialog: filtering, chronological ordering,
// majority-anchor 3-tier compatibility check, overlap detection, and defaults.
import type { ClipCodec, ClipRecord, Screenshot } from "../types";
import { playedAt } from "../utils/clips";
import { clock, count } from "../utils/format";

export type StitchTier = 1 | 2 | 3;

export interface StitchLcdTarget {
  width: number;
  height: number;
  fps: number;
  isHdr: boolean;
  codec: ClipCodec;
  trackCount: number;
}

export interface StitchOverlap {
  fromIndex: number;
  toIndex: number;
  overlapMs: number;
  message: string;
}

export interface StitchAssessment {
  tier: StitchTier;
  anchor: ClipRecord | null;
  anchorTrackCount: number;
  outlierIds: string[];
  /** Clips in the format of the others that can still only be joined by converting. */
  convertOnlyIds: string[];
  mismatchReasons: Record<string, string>;
  audioPadIds: string[];
  unifiedTracks: string[];
  lcd: StitchLcdTarget | null;
  offlineIds: string[];
  trimmedIds: string[];
  hasEditedSource: boolean;
  starredCount: number;
  totalDurationMs: number;
  totalBytes: number;
  overlaps: StitchOverlap[];
  canSubmit: boolean;
}

export interface StitchDefaults {
  clipIds: string[];
  title: string;
  allowConvert: false;
  deleteOriginals: false;
  excludedScreenshots: number;
}

const NON_VIDEO_EXTENSIONS = new Set([
  "png",
  "jpg",
  "jpeg",
  "webp",
  "jxr",
  "bmp",
  "gif",
  "svg",
  "wav",
  "mp3",
  "flac",
  "ogg",
  "m4a",
  "txt",
  "json",
  "toml",
]);

const OVERLAP_THRESHOLD_MS = 5_000;

function hasNonVideoExtension(filePath: string): boolean {
  const dot = filePath.lastIndexOf(".");
  const slash = Math.max(filePath.lastIndexOf("/"), filePath.lastIndexOf("\\"));
  if (dot <= slash || dot === filePath.length - 1) return false;
  return NON_VIDEO_EXTENSIONS.has(filePath.slice(dot + 1).toLowerCase());
}

function isClipRecord(item: ClipRecord | Screenshot): item is ClipRecord {
  return "duration_ms" in item && "codec" in item;
}

/** Separates video clips from screenshots and non-video items. */
export function filterVideoClips(items: readonly (ClipRecord | Screenshot)[]): {
  clips: ClipRecord[];
  excludedScreenshots: number;
} {
  const clips: ClipRecord[] = [];
  let excludedScreenshots = 0;
  for (const item of items) {
    if (!isClipRecord(item)) {
      excludedScreenshots += 1;
      continue;
    }
    if (item.width > 0 && item.height > 0 && item.duration_ms > 0 && !hasNonVideoExtension(item.file_path)) {
      clips.push(item);
    }
  }
  return { clips, excludedScreenshots };
}

/** Orders clips oldest first so consecutive replays play forward naturally. */
export function orderClipsChronologically(clips: readonly ClipRecord[]): ClipRecord[] {
  return [...clips].sort((a, b) => {
    const diff = playedAt(a).getTime() - playedAt(b).getTime();
    return diff !== 0 ? diff : a.id.localeCompare(b.id);
  });
}

/** Fresh dialog state: `allowConvert` and `deleteOriginals` always default to `false`. */
export function createStitchDefaults(items: readonly (ClipRecord | Screenshot)[]): StitchDefaults {
  const { clips, excludedScreenshots } = filterVideoClips(items);
  const ordered = orderClipsChronologically(clips);
  return {
    clipIds: ordered.map((c) => c.id),
    title: "",
    allowConvert: false,
    deleteOriginals: false,
    excludedScreenshots,
  };
}

export function codecLabel(codec: ClipCodec): string {
  switch (codec) {
    case "av110_bit":
      return "AV1";
    case "hevc10_bit":
      return "HEVC";
    case "h264":
      return "H.264";
  }
}

export function formatResolution(width: number, height: number): string {
  return height > width ? `${width}×${height}` : `${height}p`;
}

export function formatVideoBadge(clip: Pick<ClipRecord, "width" | "height" | "fps" | "is_hdr" | "codec">): string {
  return `${formatResolution(clip.width, clip.height)} ${clip.fps} ${clip.is_hdr ? "HDR" : "SDR"} · ${codecLabel(clip.codec)}`;
}

export function formatClipSummary(clip: ClipRecord): string {
  return `${formatVideoBadge(clip)} · ${count(clip.tracks.length, "track")}`;
}

export function sameVideoFormat(a: ClipRecord, b: ClipRecord): boolean {
  return (
    a.width === b.width &&
    a.height === b.height &&
    a.fps === b.fps &&
    a.codec === b.codec &&
    a.is_hdr === b.is_hdr
  );
}

function videoKey(clip: ClipRecord): string {
  return `${clip.width}x${clip.height}@${clip.fps}|${clip.codec}|${clip.is_hdr ? 1 : 0}`;
}

/** Canonical audio lane identity matching `crates/lumaclip-export/src/stitch.rs`. */
function canonicalLaneKey(name: string, fallbackIndex: number): { key: string; display: string } {
  const trimmed = name.trim();
  if (!trimmed) {
    return { key: `track_${fallbackIndex}`, display: `Track ${fallbackIndex + 1}` };
  }
  const lower = trimmed.toLowerCase();
  if (lower.includes("game") || lower === "desktop") {
    return { key: "game", display: "Game" };
  }
  if (lower.includes("voice") || lower.includes("discord") || lower.includes("teamspeak")) {
    return { key: "voice", display: "Voice chat" };
  }
  if (lower.includes("mic")) {
    return { key: "mic", display: "My microphone" };
  }
  if (lower.includes("other") || lower.includes("music") || lower.includes("browser")) {
    return { key: "other", display: "All other sound" };
  }
  return { key: lower, display: trimmed };
}

function canonicalRank(key: string): number {
  switch (key) {
    case "game":
      return 0;
    case "voice":
      return 1;
    case "mic":
      return 2;
    case "other":
      return 3;
    default:
      return 4;
  }
}

interface LaneId {
  key: string;
  occ: number;
  display: string;
}

function clipLanes(clip: ClipRecord): LaneId[] {
  const seen = new Map<string, number>();
  return clip.tracks.map((track, idx) => {
    const { key, display } = canonicalLaneKey(track.name, idx);
    const occ = seen.get(key) ?? 0;
    seen.set(key, occ + 1);
    return {
      key,
      occ,
      display: occ === 0 ? display : `${display} ${occ + 1}`,
    };
  });
}

function laneSignature(lanes: readonly LaneId[]): string {
  return lanes.map((l) => `${l.key}#${l.occ}`).join("|");
}

function unifiedAudioLanes(clips: readonly ClipRecord[]): {
  names: string[];
  signatures: string[];
  perClipMissing: Map<string, number>;
} {
  const entries: (LaneId & { firstSeen: number })[] = [];
  const seen = new Set<string>();
  const perClipIds = new Map<string, Set<string>>();

  for (const clip of clips) {
    const lanes = clipLanes(clip);
    const ids = new Set<string>();
    for (const lane of lanes) {
      const id = `${lane.key}#${lane.occ}`;
      ids.add(id);
      if (!seen.has(id)) {
        seen.add(id);
        entries.push({ ...lane, firstSeen: entries.length });
      }
    }
    perClipIds.set(clip.id, ids);
  }

  entries.sort((a, b) => {
    const rankA = canonicalRank(a.key);
    const rankB = canonicalRank(b.key);
    if (rankA !== rankB) return rankA - rankB;
    if (rankA < 4 && a.occ !== b.occ) return a.occ - b.occ;
    return a.firstSeen - b.firstSeen;
  });

  const perClipMissing = new Map<string, number>();
  for (const clip of clips) {
    const ids = perClipIds.get(clip.id);
    const missing = entries.filter((e) => !ids?.has(`${e.key}#${e.occ}`)).length;
    perClipMissing.set(clip.id, missing);
  }

  return {
    names: entries.map((e) => e.display),
    signatures: entries.map((e) => `${e.key}#${e.occ}`),
    perClipMissing,
  };
}

/**
 * Selects the majority video format among online clips.
 * Tie-break: longest combined duration, then earliest clip in the provided list.
 */
export function selectMajorityAnchor(clips: readonly ClipRecord[], offlineSet: ReadonlySet<string>): ClipRecord | null {
  const groups = new Map<string, { count: number; totalMs: number; first: ClipRecord }>();
  for (const clip of clips) {
    if (offlineSet.has(clip.id)) continue;
    const key = videoKey(clip);
    const current = groups.get(key);
    if (current) {
      current.count += 1;
      current.totalMs += clip.duration_ms;
    } else {
      groups.set(key, { count: 1, totalMs: clip.duration_ms, first: clip });
    }
  }
  let best: { count: number; totalMs: number; first: ClipRecord } | null = null;
  for (const group of groups.values()) {
    if (
      !best ||
      group.count > best.count ||
      (group.count === best.count && group.totalMs > best.totalMs)
    ) {
      best = group;
    }
  }
  return best?.first ?? clips[0] ?? null;
}

function dominantTrackCount(clips: readonly ClipRecord[], anchor: ClipRecord, offlineSet: ReadonlySet<string>): number {
  const counts = new Map<number, number>();
  for (const clip of clips) {
    if (offlineSet.has(clip.id) || !sameVideoFormat(anchor, clip)) continue;
    counts.set(clip.tracks.length, (counts.get(clip.tracks.length) ?? 0) + 1);
  }
  let bestTracks = anchor.tracks.length;
  let bestCount = -1;
  for (const [tracks, total] of counts) {
    if (total > bestCount || (total === bestCount && tracks > bestTracks)) {
      bestTracks = tracks;
      bestCount = total;
    }
  }
  return bestTracks;
}

function mismatchReason(anchor: ClipRecord, anchorTrackCount: number, clip: ClipRecord, offline: boolean): string {
  if (offline) return "Not connected right now";
  const diffs: string[] = [];
  if (clip.width !== anchor.width || clip.height !== anchor.height) {
    diffs.push(`${formatResolution(clip.width, clip.height)} (vs ${formatResolution(anchor.width, anchor.height)})`);
  }
  if (clip.fps !== anchor.fps) {
    diffs.push(`${clip.fps} fps (vs ${anchor.fps} fps)`);
  }
  if (clip.is_hdr !== anchor.is_hdr) {
    diffs.push(`${clip.is_hdr ? "HDR" : "SDR"} (vs ${anchor.is_hdr ? "HDR" : "SDR"})`);
  }
  if (clip.codec !== anchor.codec) {
    diffs.push(`${codecLabel(clip.codec)} (vs ${codecLabel(anchor.codec)})`);
  }
  if (clip.tracks.length !== anchorTrackCount) {
    diffs.push(`${count(clip.tracks.length, "audio track")} (vs ${anchorTrackCount})`);
  }
  return diffs.join(", ");
}

/** Deterministic LCD target matching `crates/lumaclip-export/src/stitch.rs`. */
export function computeLcdTarget(
  clips: readonly ClipRecord[],
  unifiedTrackCount: number,
  supportsAv1Hw = true
): StitchLcdTarget | null {
  if (clips.length === 0) return null;
  let smallest = clips[0];
  let minFps = clips[0].fps;
  let allHdr = clips[0].is_hdr;
  for (const clip of clips.slice(1)) {
    if (clip.height < smallest.height || (clip.height === smallest.height && clip.width < smallest.width)) {
      smallest = clip;
    }
    if (clip.fps < minFps) minFps = clip.fps;
    if (!clip.is_hdr) allHdr = false;
  }
  return {
    width: Math.max(2, smallest.width & ~1),
    height: Math.max(2, smallest.height & ~1),
    fps: Math.max(1, minFps),
    isHdr: allHdr,
    codec: supportsAv1Hw ? "av110_bit" : "hevc10_bit",
    trackCount: unifiedTrackCount,
  };
}

/** Advisory overlap detection between adjacent clips of the same game (never blocking). */
export function detectOverlaps(clips: readonly ClipRecord[]): StitchOverlap[] {
  const overlaps: StitchOverlap[] = [];
  for (let i = 0; i < clips.length - 1; i++) {
    const a = clips[i];
    const b = clips[i + 1];
    const aKey = (a.game_exe || a.game_name).toLowerCase();
    const bKey = (b.game_exe || b.game_name).toLowerCase();
    if (!aKey || aKey !== bKey) continue;
    const aEnd = playedAt(a).getTime();
    const aStart = aEnd - a.duration_ms;
    const bEnd = playedAt(b).getTime();
    const bStart = bEnd - b.duration_ms;
    const overlapMs = Math.min(aEnd, bEnd) - Math.max(aStart, bStart);
    if (overlapMs > OVERLAP_THRESHOLD_MS) {
      overlaps.push({
        fromIndex: i,
        toIndex: i + 1,
        overlapMs,
        message: `Clips ${i + 1} and ${i + 2} overlap by about ${clock(overlapMs)} — you can cut out the repeated part in the editor afterwards.`,
      });
    }
  }
  return overlaps;
}

/** Matches backend `primary_game` + default title formula in `jobs/saving.rs`. */
export function suggestStitchTitle(clips: readonly ClipRecord[]): string {
  if (clips.length === 0) return "";
  const counts = new Map<string, { name: string; count: number; latest: number }>();
  for (const clip of clips) {
    const trimmed = clip.game_name.trim();
    const key = trimmed.toLowerCase();
    const at = playedAt(clip).getTime();
    const existing = counts.get(key);
    if (existing) {
      existing.count += 1;
      if (at > existing.latest) existing.latest = at;
    } else {
      counts.set(key, { name: trimmed, count: 1, latest: at });
    }
  }
  let best: { name: string; count: number; latest: number } | null = null;
  for (const entry of counts.values()) {
    if (
      !best ||
      entry.count > best.count ||
      (entry.count === best.count && entry.latest > best.latest)
    ) {
      best = entry;
    }
  }
  const base = best?.name || "Clip";
  return `${base} (${clips.length} clips)`;
}

/** Reorders a list by moving an item from `from` index to `to` index (immutable). */
export function reorderItems<T>(items: readonly T[], from: number, to: number): T[] {
  if (from === to || from < 0 || to < 0 || from >= items.length || to >= items.length) {
    return [...items];
  }
  const next = [...items];
  const [moved] = next.splice(from, 1);
  next.splice(to, 0, moved);
  return next;
}

export interface AssessStitchOptions {
  offlineIds?: ReadonlySet<string>;
  allowConvert?: boolean;
  supportsAv1Hw?: boolean;
  /**
   * Clips whose files keep footage that they do not show, as a trim without re-encoding
   * leaves it: the answer of `stitch_preflight`. Joined by stream copy, the hidden pictures
   * would play in the middle of the new clip, so the engine refuses them unless it converts.
   */
  needsConvertIds?: ReadonlySet<string>;
}

/** What a row says of a clip that is in the right format and still cannot be copied. */
export const TRIMMED_WITHOUT_REENCODING = "Trimmed without re-encoding — can only be joined by converting";

/** Evaluates compatibility tier, outliers, audio pads, overlaps, and LCD conversion target. */
export function assessStitch(
  clips: readonly ClipRecord[],
  {
    offlineIds = new Set<string>(),
    allowConvert = false,
    supportsAv1Hw = true,
    needsConvertIds = new Set<string>(),
  }: AssessStitchOptions = {}
): StitchAssessment {
  const presentOffline = clips.filter((c) => offlineIds.has(c.id)).map((c) => c.id);
  const online = clips.filter((c) => !offlineIds.has(c.id));
  const anchor = selectMajorityAnchor(clips, offlineIds);
  const anchorTrackCount = anchor ? dominantTrackCount(clips, anchor, offlineIds) : 0;

  const mismatchReasons: Record<string, string> = {};
  const outlierIds: string[] = [];
  if (anchor) {
    for (const clip of clips) {
      const isOffline = offlineIds.has(clip.id);
      if (isOffline || !sameVideoFormat(anchor, clip)) {
        outlierIds.push(clip.id);
        mismatchReasons[clip.id] = mismatchReason(anchor, anchorTrackCount, clip, isOffline);
      }
    }
  }

  const unified = unifiedAudioLanes(online.length > 0 ? online : clips);
  const firstSig = online.length > 0 ? laneSignature(clipLanes(online[0])) : "";
  const audioMatches =
    online.length === 0 || online.every((clip) => laneSignature(clipLanes(clip)) === firstSig);

  const hasVideoMismatch = online.some((clip) => anchor !== null && !sameVideoFormat(anchor, clip));
  // Those that differ in format as well are outliers already, and are not counted twice.
  const convertOnlyIds = online
    .filter((clip) => needsConvertIds.has(clip.id) && (anchor === null || sameVideoFormat(anchor, clip)))
    .map((clip) => clip.id);
  for (const id of convertOnlyIds) mismatchReasons[id] = TRIMMED_WITHOUT_REENCODING;
  const mustConvert = hasVideoMismatch || online.some((clip) => needsConvertIds.has(clip.id));
  const tier: StitchTier = mustConvert ? 3 : audioMatches ? 1 : 2;
  const audioPadIds =
    tier === 2
      ? online.filter((clip) => (unified.perClipMissing.get(clip.id) ?? 0) > 0).map((c) => c.id)
      : [];

  const lcd = computeLcdTarget(online, unified.names.length, supportsAv1Hw);
  const trimmedIds = clips.filter((c) => c.edit !== null).map((c) => c.id);
  const hasEditedSource = clips.some((c) => c.edit !== null || c.origin === "edit");
  const starredCount = clips.filter((c) => c.starred).length;
  const totalDurationMs = clips.reduce((sum, c) => sum + c.duration_ms, 0);
  const totalBytes = clips.reduce((sum, c) => sum + c.file_size_bytes, 0);
  const overlaps = detectOverlaps(clips);
  const canSubmit =
    clips.length >= 2 && presentOffline.length === 0 && (tier !== 3 || allowConvert);

  return {
    tier,
    anchor,
    anchorTrackCount,
    outlierIds,
    convertOnlyIds,
    mismatchReasons,
    audioPadIds,
    unifiedTracks: unified.names,
    lcd,
    offlineIds: presentOffline,
    trimmedIds,
    hasEditedSource,
    starredCount,
    totalDurationMs,
    totalBytes,
    overlaps,
    canSubmit,
  };
}
