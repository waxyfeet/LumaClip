// Putting edits made in Settings on top of the settings as they are now, and the lists
// of programs in them.
import type { AppConfig } from "../types";

/**
 * The ignore and "always treat as a game" lists hold either a full path (that one program)
 * or a bare file name (every program called that; what older versions stored).
 */
export const isExePathEntry = (entry: string): boolean => /[\\/]/.test(entry);

/** File name of a list entry, for display. */
export const exeEntryFileName = (entry: string): string =>
  entry.trim().split(/[\\/]/).pop() || entry.trim();

/** Quotes off, backslashes, no `\\?\` prefix, no doubled separators. Keeps the case. */
function cleanExePath(raw: string): string {
  let entry = raw.trim().replace(/^"+|"+$/g, "").trim().replace(/\//g, "\\");
  if (/^\\\\\?\\unc\\/i.test(entry)) entry = "\\\\" + entry.slice(8);
  else if (entry.startsWith("\\\\?\\")) entry = entry.slice(4);
  const unc = entry.startsWith("\\\\");
  return (unc ? "\\\\" : "") + entry.slice(unc ? 2 : 0).replace(/\\{2,}/g, "\\");
}

/** Canonical form of a list entry for comparing (the recorder compares the same way). */
export const normalizeExeEntry = (entry: string): string => cleanExePath(entry).toLowerCase();

/**
 * Turns what the user typed or pasted into a list entry: a pasted absolute path is kept
 * (so only that copy of the program is meant), anything else becomes "Name.exe". Returns
 * "" for nothing usable, including the bare name `unknown.exe`: that is what LumaClip calls
 * every program Windows will not identify, so listing it would apply to all of them.
 */
export function parseExeEntry(raw: string): string {
  let entry = cleanExePath(raw);
  if (!entry) return "";
  const isAbsolute = entry.startsWith("\\\\") || /^[a-z]:\\/i.test(entry);
  if (!isAbsolute) entry = exeEntryFileName(entry);
  if (!entry) return "";
  if (!/\.exe$/i.test(entry)) entry += ".exe";
  if (!isAbsolute && entry.toLowerCase() === "unknown.exe") return "";
  return entry;
}

/** Whether two list entries could name the same program (same path, or same file name when either is a bare name). */
export function exeEntriesOverlap(a: string, b: string): boolean {
  const na = normalizeExeEntry(a);
  const nb = normalizeExeEntry(b);
  if (isExePathEntry(na) && isExePathEntry(nb)) return na === nb;
  return exeEntryFileName(na) === exeEntryFileName(nb);
}

/** Programs whose file has another name than people know them by. */
const KNOWN_PROGRAMS: Record<string, string> = {
  "discordptb.exe": "Discord PTB",
  "discordcanary.exe": "Discord Canary",
  "ts3client_win64.exe": "TeamSpeak 3",
  "keepassxc.exe": "KeePassXC",
};

/** What a list entry is called: "TeamSpeak", "Launcher". */
export const programName = (entry: string): string =>
  KNOWN_PROGRAMS[exeEntryFileName(entry).toLowerCase()] ?? exeEntryFileName(entry).replace(/\.exe$/i, "");

/** The list with this program in it, once. */
export const withProgram = (list: readonly string[], entry: string): string[] =>
  list.some((e) => normalizeExeEntry(e) === normalizeExeEntry(entry)) ? [...list] : [...list, entry];

/** The list without this program, in every way it may be written: else Save would bring one back. */
export const withoutProgram = (list: readonly string[], entry: string): string[] =>
  list.filter((e) => normalizeExeEntry(e) !== normalizeExeEntry(entry));

/**
 * `unknown.exe` as a bare name is what LumaClip calls every program Windows will not
 * identify (most games with anti-cheat among them). An entry for it, which older versions
 * could create, applies to all of those programs at once. A real file that happens to be
 * called unknown.exe, listed by its path, is an ordinary entry.
 */
export const isUnidentifiedExeEntry = (entry: string): boolean =>
  normalizeExeEntry(entry) === "unknown.exe";

/**
 * Applies the edits made to a list in Settings (`edited`, starting from `base`) on top of
 * the list as it is now (`live`). Settings works on a snapshot taken when it opened; the
 * recorder can change these lists meanwhile, and writing the snapshot back would undo that.
 */
export function mergeListEdits(base: string[], edited: string[], live: string[]): string[] {
  const baseKeys = new Set(base.map(normalizeExeEntry));
  const editedKeys = new Set(edited.map(normalizeExeEntry));
  // Removed by the user here; anything else that is in `live` stays.
  const merged = live.filter((e) => {
    const k = normalizeExeEntry(e);
    return !(baseKeys.has(k) && !editedKeys.has(k));
  });
  const have = new Set(merged.map(normalizeExeEntry));
  for (const e of edited) {
    const k = normalizeExeEntry(e);
    if (!baseKeys.has(k) && !have.has(k)) {
      merged.push(e);
      have.add(k);
    }
  }
  return merged;
}

export interface AppLists {
  ignored: string[];
  forced: string[];
}

/**
 * [`mergeListEdits`] for both app lists, keeping the rule the Settings dialog itself keeps:
 * an app the user has just put on "always treat as a game" is not also ignored. The ignore
 * list wins in the recorder, so an ignore entry that only exists in `live` (added while
 * the dialog was open) would otherwise make the new entry do nothing, without a sign of it.
 */
export function mergeAppLists(base: AppLists, edited: AppLists, live: AppLists): AppLists {
  const forced = mergeListEdits(base.forced, edited.forced, live.forced);
  const baseForced = new Set(base.forced.map(normalizeExeEntry));
  const addedForced = edited.forced.filter((e) => !baseForced.has(normalizeExeEntry(e)));
  const ignored = mergeListEdits(base.ignored, edited.ignored, live.ignored).filter(
    (ig) => !addedForced.some((f) => exeEntriesOverlap(ig, f))
  );
  return { ignored, forced };
}

const isPlainObject = (v: unknown): v is Record<string, unknown> =>
  typeof v === "object" && v !== null && !Array.isArray(v);

/**
 * Three-way merge for settings objects: what was changed in `edited` (relative to `base`,
 * the snapshot the editing started from) is applied on top of `live`, the settings as they
 * are now. Everything that was not touched comes from `live`, so a dialog that worked on
 * an old snapshot does not write the rest of it back. Lists and single values are taken
 * whole.
 */
export function mergeConfigEdits<T>(base: T, edited: T, live: T): T {
  if (isPlainObject(base) && isPlainObject(edited) && isPlainObject(live)) {
    const out: Record<string, unknown> = { ...live };
    for (const key of Object.keys(edited)) {
      out[key] = mergeConfigEdits(base[key], edited[key], live[key]);
    }
    return out as T;
  }
  return JSON.stringify(base) === JSON.stringify(edited) ? live : edited;
}

/**
 * The settings to save after a dialog that opened with `base` and ends with `edited`, when
 * `live` is what they are by now. The two lists of programs are merged entry by entry: the
 * recorder adds to them while a dialog is open.
 */
export function mergeSettings(base: AppConfig, edited: AppConfig, live: AppConfig): AppConfig {
  const next = mergeConfigEdits(base, edited, live);
  const lists = (c: AppConfig): AppLists => ({
    ignored: c.video.ignored_game_executables ?? [],
    forced: c.video.forced_game_executables ?? [],
  });
  const { ignored, forced } = mergeAppLists(lists(base), lists(edited), lists(live));
  return {
    ...next,
    video: { ...next.video, ignored_game_executables: ignored, forced_game_executables: forced },
  };
}

/**
 * Whether this change would empty the replay or cut it in two: another length or place of
 * the buffer, or another picture format. The recorder goes on as before until the next
 * game starts; `restartRecorder` changes it at once.
 */
export function waitsForNextGame(base: AppConfig, next: AppConfig): boolean {
  const parts = ({ buffer, video }: AppConfig) => [
    buffer.storage_mode,
    buffer.replay_duration_secs,
    buffer.ring_dir ?? null,
    video.resolution,
    video.fps,
    video.codec,
    video.quality_tier,
    video.quality_tier === "custom" ? [video.custom_cq, video.custom_max_bitrate_mbps] : null,
    video.encoder_mode ?? null,
    video.zero_cuda_contention,
    video.dual_nvenc_split_frame,
    video.ten_bit_sdr,
  ];
  return JSON.stringify(parts(base)) !== JSON.stringify(parts(next));
}
