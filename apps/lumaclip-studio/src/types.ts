export type VideoCodec = "av110_bit" | "hevc10_bit";
/** A Library clip's codec: a capture codec, or H.264 for a clip made by an SDR export. */
export type ClipCodec = VideoCodec | "h264";
export type CaptureMode = "wgc_game_window" | "dxgi_monitor";
export type ResolutionPreset = "native" | "p1080" | "p1440" | "p2160";
/** Recording quality. "archival" is the step Settings shows as High. */
export type QualityTier = "compact" | "balanced" | "archival" | "maximum" | "custom";
/**
 * What the recording favours when the game needs the whole graphics card: the game's
 * frame rate ("performance", shown as Game Performance) or the recording's picture
 * ("quality", shown as Sharper Recording). Neither changes the bitrate limit.
 */
export type EncoderMode = "performance" | "quality";
export type RingStorageMode = "disk_circular" | "ram_only";
export type ToneMapAlgorithm = "bt2390" | "aces" | "mobius";
export type AspectPreset = "original" | "ratio16x9" | "ratio9x16" | "ratio1x1";
export type RecorderState =
  | "off"
  | "idle"
  | "buffering"
  | "manual_recording"
  | "paused"
  | "privacy_blanked";

export interface HdrLightStats {
  max_cll: number;
  max_fall: number;
}

export interface PerSecondNitSample {
  sec_offset: number;
  peak_nits: number;
  avg_nits: number;
}

export interface HighlightMarker {
  id: string;
  timestamp_ms: number;
  kind: "manual_pin" | "auto_audio_spike";
  label?: string | null;
}

export interface AudioTrackMeta {
  index: number;
  name: string;
  sample_rate: number;
  channels: number;
}

export interface UploadRecord {
  id: string;
  provider: string;
  url: string;
  uploaded_at: string;
}

export interface ClipRecord {
  id: string;
  title: string;
  game_name: string;
  game_exe: string;
  file_path: string;
  thumbnail_path?: string | null;
  created_at: string;
  duration_ms: number;
  width: number;
  height: number;
  fps: number;
  codec: ClipCodec;
  is_hdr: boolean;
  hdr_stats: HdrLightStats;
  file_size_bytes: number;
  starred: boolean;
  tracks: AudioTrackMeta[];
  markers: HighlightMarker[];
  nit_timeline: PerSecondNitSample[];
  uploads: UploadRecord[];
}

/** The storage figures under the Library's sidebar. */
export interface StorageStats {
  /** Every unstarred clip, whether or not its file can be reached right now. */
  unstarred_bytes: number;
  cap_gb: number;
}

/** A place a clip's file is in that cannot be reached right now. */
export interface UnreachablePlace {
  /** The drive or share (`F:\`) when that is what is away, else the folder. Never empty. */
  place: string;
  /**
   * True: the whole drive or share is away (a memory card that was taken out) and may come
   * back by itself. False: the drive is there and the folder is not (moved, renamed, deleted).
   */
  is_drive: boolean;
}

/**
 * Which clips cannot be reached right now. Read apart from the clip list: finding out
 * means asking Windows about drives, which can take a while when one is a share that is off.
 */
export interface OfflineState {
  /** Clip id to the place its file is in, for the clips that cannot be reached. */
  clips: Record<string, UnreachablePlace>;
  /** The drive new clips are saved to, when it is not connected right now. */
  clips_drive_offline?: string | null;
}

/**
 * What deleting a clip from the Library did. The delete is sent with the question the
 * user answered (delete the file, or remove the entry and leave the file), and when that
 * no longer fits the clip, nothing is changed.
 */
export type DeleteClipOutcome =
  | { result: "deleted" }
  | { result: "entry_removed"; place: UnreachablePlace }
  | { result: "place_is_back" }
  | { result: "place_is_away"; place: UnreachablePlace }
  | { result: "not_found" };

/** The listed clips that cannot be reached right now, and where they are. */
export interface OfflineClips {
  /** Their ids, in list order. */
  ids: string[];
  /** Drives and shares that are away, each once, in the order first seen. */
  drives: string[];
  /** Folders that were not found on a drive that is there, each once. */
  folders: string[];
  /** How many of the clips are on those drives, and how many in those folders. */
  onDrives: number;
  inFolders: number;
  /** Size of the unstarred ones: the storage cap leaves them out. */
  unstarredBytes: number;
}

/** Where the clip `id` is when it cannot be reached right now, else null. */
export function unreachablePlaceOf(unreachable: OfflineState["clips"], id: string): UnreachablePlace | null {
  return Object.prototype.hasOwnProperty.call(unreachable, id) ? unreachable[id] : null;
}

/** Windows does not tell `F:\` from `f:\`: the same place written two ways is one place. */
const hasPlace = (places: string[], place: string) =>
  places.some((p) => p.toLowerCase() === place.toLowerCase());

export function summarizeOfflineClips(
  clips: ReadonlyArray<Pick<ClipRecord, "id" | "starred" | "file_size_bytes">>,
  unreachable: OfflineState["clips"]
): OfflineClips {
  const out: OfflineClips = { ids: [], drives: [], folders: [], onDrives: 0, inFolders: 0, unstarredBytes: 0 };
  for (const c of clips) {
    const where = unreachablePlaceOf(unreachable, c.id);
    if (!where) continue;
    out.ids.push(c.id);
    const places = where.is_drive ? out.drives : out.folders;
    if (!hasPlace(places, where.place)) places.push(where.place);
    if (where.is_drive) out.onDrives += 1;
    else out.inFolders += 1;
    if (!c.starred) out.unstarredBytes += Math.max(0, c.file_size_bytes || 0);
  }
  return out;
}

/** "F:\", "F:\ and G:\", or "3 locations": short enough for a heading. */
export function describeOfflinePlaces(locations: string[]): string {
  if (locations.length === 0) return "";
  if (locations.length === 1) return locations[0];
  if (locations.length === 2) return `${locations[0]} and ${locations[1]}`;
  return `${locations.length} locations`;
}

const clipCount = (n: number) => `${n} clip${n === 1 ? "" : "s"}`;

/**
 * The Library's notice about clips that cannot be reached and about a clips drive that is
 * away: a heading and what it means. Null when there is nothing to say.
 *
 * A drive that is away comes back by itself, and its clips are kept until it does. A
 * folder that is gone from a drive that is there is another matter, and the notice says
 * so: when a folder of that name exists again without the files (LumaClip makes one when
 * it saves a clip there), the clips count as deleted and leave the Library.
 */
export function offlineNotice(
  offline: OfflineClips,
  clipsDriveOffline: string | null | undefined
): { heading: string; body: string } | null {
  // One spelling of the drive throughout: the one the clips' own entries use, if any.
  const sameDrive = clipsDriveOffline
    ? offline.drives.find((d) => d.toLowerCase() === clipsDriveOffline.toLowerCase())
    : undefined;
  const clipsAreOnIt = sameDrive !== undefined;
  const clipsDrive = sameDrive ?? clipsDriveOffline ?? null;
  const drives = clipsDrive && !clipsAreOnIt ? [clipsDrive, ...offline.drives] : offline.drives;
  if (drives.length === 0 && offline.folders.length === 0) return null;

  const onlyDrives = offline.folders.length === 0;
  const onlyFolders = drives.length === 0;
  const heading = onlyDrives
    ? `${describeOfflinePlaces(drives)} ${drives.length === 1 ? "is" : "are"} not connected`
    : onlyFolders
      ? offline.folders.length === 1
        ? `Folder not found: ${offline.folders[0]}`
        : `${offline.folders.length} clip folders were not found`
      : "Some clips cannot be reached";

  const parts: string[] = [];
  if (offline.onDrives > 0) {
    const one = offline.onDrives === 1;
    // "there" only when the heading names one drive, and that is the one.
    const where = onlyDrives && drives.length === 1 ? "there" : `on ${describeOfflinePlaces(offline.drives)}`;
    parts.push(
      `${clipCount(offline.onDrives)} ${one ? "is" : "are"} stored ${where}. ${one ? "It stays" : "They stay"} in the Library and ${
        one ? "opens" : "open"
      } again once ${offline.drives.length === 1 ? "the drive is" : "the drives are"} back.`
    );
  }
  if (offline.inFolders > 0) {
    const one = offline.inFolders === 1;
    parts.push(
      onlyFolders && offline.folders.length === 1
        ? `${clipCount(offline.inFolders)} ${one ? "was" : "were"} saved there. The folder may have been moved, renamed or deleted: put it back and ${
            one ? "the clip opens" : "they open"
          } again.`
        : `${clipCount(offline.inFolders)} ${one ? "is" : "are"} in ${
            offline.folders.length === 1
              ? `a folder that was not found (${offline.folders[0]})`
              : `${offline.folders.length} folders that were not found`
          }: moved, renamed or deleted.`
    );
    // What happens next is not safe, and the user cannot see it coming. LumaClip makes
    // the clips folder itself in more than one place (saving a clip, the folder button,
    // reading settings that point straight at it), so no single cause is named as the
    // only one.
    parts.push(
      offline.folders.length === 1
        ? `If a folder of that name appears again without the files, ${
            one ? "this clip is" : "these clips are"
          } dropped from the Library. LumaClip can make one itself, for example when it saves a clip or opens the clips folder.`
        : "If one of those folders appears again without its files, the clips that were in it are dropped from the Library. LumaClip can make a folder itself, for example when it saves a clip or opens the clips folder."
    );
  }
  if (clipsDrive) {
    parts.push(
      `New clips are saved to ${clipsDrive}${
        clipsAreOnIt ? " too" : ""
      }. Saving a clip will fail until it is reconnected or another clips folder is chosen.`
    );
  }
  return { heading, body: parts.join(" ") };
}

/** What a clip's card says when its file cannot be reached: a short label and the detail. */
export function offlineBadge(where: UnreachablePlace): { label: string; detail: string } {
  return where.is_drive
    ? { label: "Not connected", detail: `The file is on ${where.place}, which is not connected right now` }
    : { label: "Folder not found", detail: `The folder was not found: ${where.place}` };
}

/** The question asked before a clip that cannot be reached is taken out of the Library. */
export function removeEntryQuestion(where: UnreachablePlace): string {
  return where.is_drive
    ? `Remove from Library? The file on ${where.place} is not deleted.`
    : "Remove from Library? No file is deleted: the folder was not found.";
}

/**
 * What to say after the user asked for a refresh of the Library. Said every time: a
 * refresh that changes nothing on screen otherwise looks like a button that does nothing.
 * `offline` is null when it could not be found out which clips can be reached.
 */
export function libraryRefreshMessage(total: number, removed: number, offline: OfflineClips | null): string {
  const removedPart =
    removed > 0
      ? `Removed ${clipCount(removed)} whose ${removed === 1 ? "file was" : "files were"} deleted. `
      : "";
  if (!offline) {
    return `${removedPart}The Library was read again (${clipCount(total)}), but LumaClip could not check which drives are connected.`;
  }
  if (offline.ids.length > 0) {
    const n = clipCount(offline.ids.length);
    if (offline.folders.length === 0) {
      const one = offline.drives.length === 1;
      return `${removedPart}${describeOfflinePlaces(offline.drives)} ${one ? "is" : "are"} not connected: ${n} cannot be opened until ${
        one ? "it is" : "they are"
      } back.`;
    }
    if (offline.drives.length === 0) {
      return `${removedPart}${n} cannot be opened: ${
        offline.folders.length === 1
          ? `the folder ${offline.folders[0]} was not found`
          : `${offline.folders.length} folders were not found`
      }.`;
    }
    return `${removedPart}${n} cannot be opened: their drive is not connected or their folder was not found.`;
  }
  if (removed > 0) return removedPart.trim();
  return total === 0 ? "Library is up to date: no clips yet." : `Library is up to date: ${clipCount(total)}.`;
}

/**
 * The same, when the question about the drives has not been answered after a few seconds
 * (a share that is switched off keeps Windows waiting): the list itself is already read.
 */
export function libraryRefreshPendingMessage(total: number, removed: number): string {
  const removedPart =
    removed > 0
      ? `Removed ${clipCount(removed)} whose ${removed === 1 ? "file was" : "files were"} deleted. `
      : "";
  return `${removedPart}The Library was read again (${clipCount(total)}). LumaClip is still checking which drives are connected.`;
}

/** What to say after a delete was asked for in the Library. */
export function deleteClipMessage(title: string, outcome: DeleteClipOutcome): string {
  switch (outcome.result) {
    case "deleted":
      return `Deleted "${title}".`;
    case "entry_removed":
      return outcome.place.is_drive
        ? `Removed "${title}" from the Library. Its file was not deleted: ${outcome.place.place} is not connected.`
        : `Removed "${title}" from the Library. No file was deleted: its folder was not found.`;
    case "place_is_back":
      return `Nothing was removed: the place "${title}" was saved in can be reached again. Use the trash button once more if you want the clip deleted.`;
    case "place_is_away":
      return outcome.place.is_drive
        ? `Nothing was deleted: "${title}" is on ${outcome.place.place}, which is not connected. Use the trash button once more to take it out of the Library only.`
        : `Nothing was deleted: the folder of "${title}" was not found. Use the trash button once more to take it out of the Library only.`;
    case "not_found":
      return `"${title}" was already gone from the Library.`;
  }
}

/** What to say after the clips that cannot be reached were taken out of the Library. */
export function removeOfflineMessage(asked: number, removed: number): string {
  if (removed <= 0) {
    return `Nothing was removed: ${
      asked === 1 ? "that clip" : "those clips"
    } can be reached again or ${asked === 1 ? "was" : "were"} already gone from the Library.`;
  }
  if (removed < asked) {
    const rest =
      asked - removed === 1
        ? "the other can be reached again or was already gone"
        : "the rest can be reached again or were already gone";
    return `Removed ${removed} of ${clipCount(asked)} from the Library; ${rest}. No file was deleted.`;
  }
  return `Removed ${clipCount(removed)} from the Library. No file was deleted.`;
}

/** What a save in progress is saving: the replay buffer, or a manual recording. */
export type SaveKind = "replay" | "recording";

/** A save the recorder has accepted and not finished yet. */
export interface SaveInProgress {
  save_id: string;
  kind: SaveKind;
  game_name: string;
}

export interface DaemonTelemetry {
  state: RecorderState;
  active_game?: string | null;
  active_game_exe?: string | null;
  /** Full path of that program, when Windows lets LumaClip read it. */
  active_game_path?: string | null;
  capture_mode: CaptureMode;
  width: number;
  height: number;
  fps: number;
  codec: VideoCodec;
  is_hdr: boolean;
  current_peak_nits: number;
  sdr_white_level_nits: number;
  gpu_shader_ms: number;
  nvenc_encode_ms: number;
  dropped_frames: number;
  buffered_secs: number;
  daemon_ram_mb: number;
  ring_disk_mb: number;
  active_audio_tracks: string[];
  hotkey_warnings: string[];
  dropped_gops: number;
  replay_enabled: boolean;
  audio_peak_db: number;
  /**
   * Video memory the recorder holds on the graphics card, in MiB (0 when Windows cannot
   * say). This window's own video memory belongs to other processes and is not in it.
   */
  gpu_vram_mb: number;
  /** Recorded frames that were the frame before, encoded again without converting it. */
  repeated_frames: number;
  /**
   * The saves under way right now. Each is also announced as it starts and ends
   * (`save_started`, `save_ended`); this is for a window that was not listening then.
   */
  saves_in_progress?: SaveInProgress[];
}

export type RecorderUiEvent =
  | {
      kind: "replay_saved";
      clip_id: string;
      file_path: string;
      game_name: string;
      duration_ms: number;
    }
  | { kind: "thumbnail_ready"; clip_id: string; thumbnail_path: string }
  | {
      kind: "screenshot_saved";
      screenshot_id: string;
      file_path: string;
      game_name: string;
      is_hdr: boolean;
    }
  | { kind: "screenshot_thumbnail_ready"; screenshot_id: string; thumbnail_path: string }
  | { kind: "marker_dropped"; label: string }
  | { kind: "manual_record_toggled"; recording: boolean }
  | { kind: "replay_toggled"; enabled: boolean }
  | { kind: "status_changed" }
  | { kind: "pipeline_error"; message: string }
  /** A save was accepted. Sent before any footage is read; one `save_ended` follows. */
  | { kind: "save_started"; save: SaveInProgress }
  /** That save is over. `clip_id`: the clip it made, null when it made none. */
  | { kind: "save_ended"; save_id: string; clip_id: string | null };

export interface PreparedAudioLane {
  track_index: number;
  name: string;
  audio_url: string;
  peaks: number[];
}

export interface PreparedEditorBundle {
  clip: ClipRecord;
  video_url: string;
  proxy_url?: string | null;
  audio_tracks: PreparedAudioLane[];
  audio_ready: boolean;
  filmstrip_urls: string[];
}

export interface CropSettings {
  aspect: AspectPreset;
  pan_x: number;
  pan_y: number;
}

export interface CutRangeMs {
  start_ms: number;
  end_ms: number;
}

export interface EditOptions {
  cut_ranges: CutRangeMs[];
  speed: number;
  crop?: CropSettings | null;
  audio_fade: boolean;
  cut_fade?: boolean;
}

export interface FfmpegStatus {
  found: boolean;
  path?: string | null;
  version?: string | null;
}

export interface ToneMapParams {
  algorithm: ToneMapAlgorithm;
  target_peak_nits: number;
  exposure: number;
  saturation: number;
  contrast: number;
}

export interface TrackMixSetting {
  track_index: number;
  muted: boolean;
  gain: number;
  noise_reduction: boolean;
}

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

/** Recordings that could not be saved and were set aside by the recorder. */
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

/** Answer of the host's `resolve_program_path`. */
export interface ResolvedProgramPath {
  path: string;
  /** False when the file could not be looked at and `path` is what was typed. */
  verified: boolean;
}

/** Answer of the host's `retry_unsaved_recordings`. */
export interface UnsavedRetryInfo {
  saved: number;
  failed: number;
  discarded: number;
  last_error: string | null;
}

export interface UnsavedRecordingsInfo {
  count: number;
  total_bytes: number;
  folders: string[];
}

/** How much smaller "Shrink Recording" should make the file. */
export type ShrinkStrength = "light" | "strong";

/** What `shrink_clip` did. `shrunk: false`: the recording was left as it was (see `note`). */
export interface ShrinkClipOutcome {
  clip: ClipRecord;
  shrunk: boolean;
  note: string | null;
  before_bytes: number;
  after_bytes: number;
}

/** "120.0 MB to 84.2 MB, 30% smaller": what a shrink saved, in the app's own units. */
export function shrinkSaving(beforeBytes: number, afterBytes: number): string {
  const percent =
    beforeBytes > 0 ? Math.round(((beforeBytes - afterBytes) / beforeBytes) * 100) : 0;
  return `${formatBytes(beforeBytes)} to ${formatBytes(afterBytes)}, ${percent}% smaller`;
}

export interface ExportResult {
  output_path: string;
  file_size_bytes: number;
  copied_to_clipboard: boolean;
  /** Real duration of the written file. */
  duration_ms: number;
  /** Source ranges actually written; a stream-copied trim starts on the keyframe before the in-point. */
  kept_segments_ms: [number, number][];
  speed: number;
  /** True when the video was copied bit-exact (no re-encode). */
  video_stream_copied: boolean;
  /** True when an HDR clip was tone-mapped by the CPU fallback instead of the GPU. */
  tonemap_cpu_fallback?: boolean;
  /** Why the GPU attempt failed, when the export fell back to the CPU tone-mapper. */
  tonemap_fallback_cause?: "filter_missing" | "attempt_failed" | null;
  /** FFmpeg video encoder that wrote the file, or "copy" for a stream copy. */
  video_encoder?: string | null;
}

export interface DiscordWebhookTarget {
  id: string;
  name: string;
  has_secret: boolean;
}

export type SettingsTab = "video" | "audio" | "buffer" | "sharing";

export interface DiscordFitPlan {
  out_width: number;
  out_height: number;
  out_fps: number;
  video_bitrate_kbps: number;
  audio_bitrate_kbps: number;
  estimated_size_bytes: number;
  /** False when the selection cannot fit the limit at any acceptable quality. */
  fits_limit?: boolean;
  /** Longest selection (seconds, after speed changes) that would fit the limit. */
  max_fit_duration_secs?: number;
  /** True when the clip fits, but 720p gets too few bits to look sharp. */
  below_sharpness_floor?: boolean;
}

/** Sizes the size-fitter offers as buttons, in MB; any other size can be typed. */
export const SIZE_CHOICES_MB = [10, 20, 25, 50, 100];
/** Range of a typed size, in MB. */
export const CUSTOM_SIZE_MIN_MB = 5;
export const CUSTOM_SIZE_MAX_MB = 500;

/** A typed size as a whole number of MB within the allowed range, or null. */
export function parseCustomSizeMb(text: string): number | null {
  if (!/^\s*\d+\s*$/.test(text)) return null;
  const mb = Number(text);
  return mb >= CUSTOM_SIZE_MIN_MB && mb <= CUSTOM_SIZE_MAX_MB ? mb : null;
}

export type ExportQuality = "smaller" | "balanced" | "best";
export type ExportCodec = "auto" | "h264" | "hevc" | "av1";

/** The Export tab's choices for an SDR export. */
export interface OutputOptions {
  quality: ExportQuality;
  codec: ExportCodec;
  /** Scale down to this height if the picture is taller; null keeps the size. */
  max_height: number | null;
  /** Reduce to this frame rate if the clip's is higher; null keeps it. */
  max_fps: number | null;
}

/** NVENC's H.264 encoder cannot take a picture wider or taller than this many pixels. */
export const H264_MAX_DIMENSION = 4096;

/**
 * The size an SDR export of a `width` x `height` picture comes out at under a height limit,
 * as the exporter computes it: never below 720p, never enlarged, even numbers.
 *
 * `cropRatio` is the ratio (width over height) of the crop that made this picture, or null
 * when it was not cropped. A cropped picture is scaled to the crop's own shape: the crop
 * box is cut to even numbers and is slightly off it.
 */
export function exportPictureSize(
  width: number,
  height: number,
  maxHeight: number | null,
  cropRatio: number | null = null
): { width: number; height: number } {
  const cap = maxHeight === null ? null : Math.max(720, maxHeight);
  if (cap === null || height <= cap) return { width, height };
  const h = cap - (cap % 2);
  if (cropRatio !== null) {
    const nearestEven = Math.round((h * cropRatio) / 2) * 2;
    return { width: Math.min(Math.max(2, nearestEven), Math.max(2, width)), height: h };
  }
  const w = Math.max(2, Math.round((width * h) / Math.max(1, height)));
  return { width: w - (w % 2), height: h };
}

/** Whether a crop to `ratio` changes a `width` x `height` picture, as the exporter decides it. */
export function cropApplies(width: number, height: number, ratio: number | null): boolean {
  return ratio !== null && width >= 4 && height >= 4 && Math.abs(width / height - ratio) >= 0.01;
}

/**
 * The size of the picture after a crop to `ratio` (width over height; null for none), as
 * the exporter cuts it: the largest even-sized box of that shape inside the picture.
 */
export function exportCropSize(
  width: number,
  height: number,
  ratio: number | null
): { width: number; height: number } {
  const even = (n: number) => n - (n % 2);
  if (ratio === null || !cropApplies(width, height, ratio)) return { width, height };
  if (width / height > ratio) {
    const h = Math.max(2, even(height));
    return { width: Math.min(Math.max(2, even(Math.round(h * ratio))), even(width)), height: h };
  }
  const w = Math.max(2, even(width));
  return { width: w, height: Math.min(Math.max(2, even(Math.round(w / ratio))), even(height)) };
}

/** A resolution an export can be scaled down to: the height limit to send and its name. */
export interface ResolutionChoice {
  maxHeight: number;
  label: string;
}

/**
 * The resolutions a `width` x `height` picture can be scaled down to. A landscape or square
 * picture is named by its height (1080p); an upright one is limited by its long side and
 * named by its size (1080 x 1920), since "1080p" would be read as its width.
 */
export function resolutionChoices(
  width: number,
  height: number,
  cropRatio: number | null = null
): ResolutionChoice[] {
  const upright = height > width;
  return smallerChoices(upright ? [2560, 1920, 1280] : [1440, 1080, 720], height).map((h) => {
    const size = exportPictureSize(width, height, h, cropRatio);
    return { maxHeight: h, label: upright ? `${size.width} x ${size.height}` : `${h}p` };
  });
}

/** A limit that is one of `choices`, or none: a limit that would change nothing is dropped. */
/** A length for a sentence: "45 s", "2 min 20 s". Whole seconds, never "2 min 60 s". */
export function formatFitDuration(secs: number): string {
  const whole = Math.max(1, Math.round(secs));
  if (whole < 90) return `${whole} s`;
  return `${Math.floor(whole / 60)} min ${whole % 60} s`;
}

export function limitAmong(limit: number | null | undefined, choices: number[]): number | null {
  return limit != null && choices.includes(limit) ? limit : null;
}

export type ExportPresetId = "vertical" | "x" | "youtube_sdr";

/** A ready-made set of Export tab choices for one place a clip is posted. */
export interface ExportPreset {
  id: ExportPresetId;
  label: string;
  /** The crop the preset sets. `null` leaves the crop as it is. */
  crop: AspectPreset | null;
  quality: ExportQuality;
  codec: ExportCodec;
  /** Height limit for a landscape or square picture, and for an upright one. */
  maxHeight: { landscape: number | null; upright: number | null };
  maxFps: number | null;
  /** The longest clip and largest file the target takes, where that is known. */
  maxSeconds: number | null;
  maxMb: number | null;
  /** Offered only for HDR clips. */
  hdrClipsOnly: boolean;
  summary: string;
  /** Said when the selection or the file is over a limit. */
  limitNote: string;
}

export const EXPORT_PRESETS: ExportPreset[] = [
  {
    id: "vertical",
    label: "Shorts / Reels / TikTok",
    crop: "ratio9x16",
    quality: "best",
    codec: "auto",
    maxHeight: { landscape: 1080, upright: 1920 },
    maxFps: 60,
    maxSeconds: 180,
    maxMb: null,
    hdrClipsOnly: false,
    summary: "Upright 9:16, up to 1080 x 1920 and 60 fps, H.264, Best quality. Drag the picture to choose what the crop keeps.",
    limitNote: "YouTube Shorts take up to 3 minutes (checked December 2026); Reels and TikTok have limits of their own.",
  },
  {
    id: "x",
    label: "X",
    crop: null,
    quality: "best",
    codec: "auto",
    maxHeight: { landscape: 1080, upright: 1920 },
    maxFps: 60,
    maxSeconds: 140,
    maxMb: 512,
    hdrClipsOnly: false,
    summary: "Up to 1080p and 60 fps, H.264, Best quality.",
    limitNote: "Without Premium, X takes up to 2 min 20 s and 512 MB (checked December 2026).",
  },
  {
    id: "youtube_sdr",
    label: "YouTube (SDR)",
    crop: null,
    quality: "best",
    codec: "auto",
    maxHeight: { landscape: null, upright: null },
    maxFps: null,
    maxSeconds: null,
    maxMb: null,
    hdrClipsOnly: true,
    summary: "Standard-range picture at the recording's size and frame rate, H.264, Best quality. To upload in HDR, use the YouTube tab instead.",
    limitNote: "",
  },
];

/** The Export tab choices `preset` sets for a picture that is upright or not. */
export function presetChoices(preset: ExportPreset, upright: boolean): OutputOptions {
  return {
    quality: preset.quality,
    codec: preset.codec,
    max_height: upright ? preset.maxHeight.upright : preset.maxHeight.landscape,
    max_fps: preset.maxFps,
  };
}

/**
 * Whether what `preset` sets is what is in effect. `crop` is the crop in effect ("original"
 * for none) and `sdr` says whether the export is a standard-range one.
 *
 * Two presets can set the same choices (X and the upright preset, for an upright picture),
 * so this cannot say which preset is meant: the editor keeps the one that was clicked and
 * asks here whether it still holds.
 */
export function presetInEffect(
  preset: ExportPreset,
  choices: OutputOptions,
  crop: AspectPreset,
  upright: boolean,
  sdr: boolean
): boolean {
  const want = presetChoices(preset, upright);
  return (
    sdr &&
    (preset.crop === null || preset.crop === crop) &&
    want.quality === choices.quality &&
    want.codec === choices.codec &&
    want.max_height === choices.max_height &&
    want.max_fps === choices.max_fps
  );
}

/** What of `preset`'s limits a selection of `seconds`, or a file of `bytes`, is over. */
export function presetLimitExceeded(
  preset: ExportPreset,
  seconds: number,
  bytes: number | null
): "length" | "size" | null {
  // Half a second of slack: lengths are shown in whole seconds, and "2 min 20 s is over
  // 2 min 20 s" helps no one. Sizes are counted the way the app shows them (1024 x 1024).
  if (preset.maxSeconds !== null && seconds >= preset.maxSeconds + 0.5) return "length";
  if (preset.maxMb !== null && bytes !== null && bytes > preset.maxMb * 1024 * 1024) return "size";
  return null;
}

/** Heights (and frame rates) an export can be reduced to: those below the clip's own. */
export function smallerChoices(choices: number[], own: number): number[] {
  return choices.filter((c) => c < own);
}

export interface MonitorCapabilityInfo {
  monitor_index: number;
  device_name: string;
  width: number;
  height: number;
  refresh_hz: number;
  is_hdr: boolean;
  max_luminance_nits: number;
  sdr_white_level_nits: number;
}

export interface HardwareCapabilities {
  gpu_name: string;
  dedicated_vram_mb: number;
  is_rtx_40_plus: boolean;
  supports_av1_10bit: boolean;
  supports_hevc_10bit: boolean;
  supports_split_frame: boolean;
  monitors: MonitorCapabilityInfo[];
}

export interface AudioDeviceInfo {
  id: string;
  name: string;
  is_default: boolean;
}

export interface AppConfig {
  /** The Export tab's starting point: the choices last made there by hand. */
  export_choices?: OutputOptions;
  video: {
    capture_mode: CaptureMode;
    resolution: ResolutionPreset;
    fps: number;
    codec: VideoCodec;
    quality_tier: QualityTier;
    custom_cq: number;
    custom_max_bitrate_mbps: number;
    /** "Priority" in Settings. Settings saved before the setting existed have none. */
    encoder_mode?: EncoderMode;
    /** `false` turns Temporal AQ on; it only has an effect with `encoder_mode` "quality". */
    zero_cuda_contention: boolean;
    dual_nvenc_split_frame: boolean;
    ten_bit_sdr: boolean;
    capture_cursor: boolean;
    monitor_index: number;
    allow_desktop_recording: boolean;
    ignored_game_executables?: string[];
    /** Executables always treated as games, bypassing automatic detection. */
    forced_game_executables?: string[];
  };
  audio: {
    capture_game_track: boolean;
    capture_voice_track: boolean;
    capture_mic_track: boolean;
    capture_other_desktop_track: boolean;
    voice_app_executables: string[];
    mic_device_id?: string | null;
    aac_bitrate_kbps: number;
    auto_highlight_audio_spikes: boolean;
    spike_threshold_db: number;
  };
  buffer: {
    storage_mode: RingStorageMode;
    replay_duration_secs: number;
    ring_dir?: string | null;
    clips_dir: string;
    max_unstarred_storage_gb: number;
  };
  hotkeys: {
    save_replay: string;
    drop_marker: string;
    toggle_manual_record: string;
    toggle_replay?: string | null;
    /** Saves a picture of the frame being captured; unset on installs from before it existed. */
    take_screenshot?: string | null;
  };
  screenshots?: {
    /** For a screenshot taken in HDR: also keep the untouched capture as a JPEG XR file. */
    keep_hdr_original: boolean;
  };
  privacy: {
    enabled: boolean;
    blocked_executables: string[];
    blocked_title_substrings: string[];
  };
  upload: {
    discord_webhooks: DiscordWebhookTarget[];
    default_discord_limit_mb: number;
    default_discord_use_av1: boolean;
  };
  ffmpeg_path?: string | null;
  start_with_windows: boolean;
  show_save_toast: boolean;
  replay_enabled: boolean;
  onboarding_completed: boolean;
  game_profiles: Record<string, unknown>;
}

export function formatTimecode(ms: number): string {
  const totalSec = Math.max(0, ms / 1000);
  const mins = Math.floor(totalSec / 60);
  const secs = Math.floor(totalSec % 60);
  const cs = Math.floor((totalSec * 100) % 100);
  return `${String(mins).padStart(2, "0")}:${String(secs).padStart(2, "0")}.${String(cs).padStart(2, "0")}`;
}

export function formatBytes(bytes: number): string {
  if (bytes >= 1024 ** 3) return `${(bytes / 1024 ** 3).toFixed(2)} GB`;
  if (bytes >= 1024 ** 2) return `${(bytes / 1024 ** 2).toFixed(1)} MB`;
  if (bytes >= 1024) return `${(bytes / 1024).toFixed(0)} KB`;
  return `${bytes} B`;
}

export const MIN_REPLAY_DURATION_SECS = 15;
export const MAX_REPLAY_DURATION_SECS = 1200;

export const REPLAY_DURATION_PRESETS: ReadonlyArray<{ secs: number; label: string }> = [
  { secs: 30, label: "30s" },
  { secs: 60, label: "1m" },
  { secs: 120, label: "2m" },
  { secs: 300, label: "5m" },
  { secs: 600, label: "10m" },
  { secs: 1200, label: "20m" },
];

/** The recording quality steps that come with a fixed bitrate limit, lowest first. */
export type QualityStep = Exclude<QualityTier, "custom">;

/**
 * Bitrate limit of each quality step in Mbps for AV1, by picture size (1080p, 1440p, 4K)
 * and frame rate (below 100 fps, 100 fps and up). The same table as
 * `VideoConfig::resolve_encode_params` in crates/lumaclip-core/src/config.rs. Both are
 * tested against crates/lumaclip-core/tests/data/recording-bitrates.json: change all three.
 */
const QUALITY_STEP_LIMITS_MBPS: Record<QualityStep, [[number, number], [number, number], [number, number]]> = {
  compact: [[8, 12], [14, 21], [22, 33]],
  balanced: [[12, 18], [20, 30], [32, 48]],
  archival: [[22, 33], [35, 52], [55, 82]],
  maximum: [[45, 65], [70, 100], [100, 140]],
};

/** The quality steps as Settings names them. "archival" is shown as High. */
export const QUALITY_STEPS: ReadonlyArray<{ tier: QualityStep; name: string; note?: string }> = [
  { tier: "compact", name: "Compact" },
  { tier: "balanced", name: "Balanced", note: "Recommended" },
  { tier: "archival", name: "High" },
  { tier: "maximum", name: "Maximum" },
];

export const MIN_CUSTOM_BITRATE_MBPS = 5;
export const MAX_CUSTOM_BITRATE_MBPS = 200;

/** The two recording priorities as Settings names them, the default first. */
export const ENCODER_MODES: ReadonlyArray<{ mode: EncoderMode; name: string; note?: string }> = [
  { mode: "performance", name: "Game Performance", note: "Recommended" },
  { mode: "quality", name: "Sharper Recording" },
];

/**
 * The priority these video settings ask for. Settings saved by a version without the
 * setting have none, and a later version may know more names: the recorder then uses
 * Game Performance (`encoder_mode_or_default` in crates/lumaclip-core/src/config.rs),
 * and so does this.
 */
export function encoderModeOf(video: { encoder_mode?: string | null }): EncoderMode {
  return video.encoder_mode === "quality" ? "quality" : "performance";
}

/** A priority as a choice in a list: "Game Performance (Recommended)". */
export function encoderModeLabel(mode: { name: string; note?: string }): string {
  return `${mode.name}${mode.note ? ` (${mode.note})` : ""}`;
}

/**
 * What the chosen priority does to the game and to the recording. Says in both cases
 * that the bitrate limit is not what it changes: that is the setting above it. (Below the
 * limit the two do not spend exactly the same bits, so it promises the limit only.)
 */
export function describeEncoderMode(video: { encoder_mode?: string | null }): string {
  return encoderModeOf(video) === "quality"
    ? "Sharper Recording: every frame is analysed twice and its detail redistributed, for a slightly sharper picture within the same bitrate limit. That work runs on the part of the graphics card your game renders with and needs more video memory, so a game that already uses the whole card can lose frames."
    : "Game Performance: every frame is encoded once, on the graphics card's dedicated video encoder, which your game does not use. Same bitrate limit; fast scenes are very slightly softer than with Sharper Recording.";
}

/**
 * The picture height a recording is expected to have: the chosen size, never more than
 * the monitor. With "Native" it is the monitor's height (4K when the monitor is not known).
 */
export function expectedRecordingHeight(
  config: AppConfig,
  hardware: HardwareCapabilities | null
): number {
  const monH =
    hardware?.monitors.find((m) => m.monitor_index === config.video.monitor_index)?.height ?? 2160;
  if (config.video.resolution === "p1080") return Math.min(monH, 1080);
  if (config.video.resolution === "p1440") return Math.min(monH, 1440);
  if (config.video.resolution === "p2160") return Math.min(monH, 2160);
  return monH;
}

/**
 * The most a recording may use, in Mbps, with these video settings at picture height
 * `outH`; `tier` asks about another quality step than the chosen one. HEVC gets 30 % more
 * than AV1 for the same picture, also in Custom, so with HEVC this is more than was typed.
 */
export function recordingBitrateLimitMbps(
  video: AppConfig["video"],
  outH: number,
  tier: QualityTier = video.quality_tier
): number {
  const hevcMult = video.codec === "hevc10_bit" ? 1.3 : 1.0;
  // A name that is not in the table (only Custom, unless the settings come from another
  // version) is worked out the way Custom is.
  const limits = tier === "custom" ? undefined : QUALITY_STEP_LIMITS_MBPS[tier];
  const baseMaxMbps = limits
    ? limits[outH >= 2000 ? 2 : outH >= 1350 ? 1 : 0][video.fps >= 100 ? 1 : 0]
    : Math.min(MAX_CUSTOM_BITRATE_MBPS, Math.max(MIN_CUSTOM_BITRATE_MBPS, video.custom_max_bitrate_mbps));
  return Math.round(Math.fround(baseMaxMbps * Math.fround(hevcMult)));
}

/** A quality step as a choice in a list: "Balanced · 20 Mbps (Recommended)". */
export function qualityStepLabel(step: { name: string; note?: string }, mbps: number): string {
  return `${step.name} · ${mbps} Mbps${step.note ? ` (${step.note})` : ""}`;
}

/**
 * One sentence on what the chosen quality costs: the bitrate limit, what it was worked
 * out for, and the most a minute of recording can weigh.
 */
export function describeRecordingBitrate(config: AppConfig, hardware: HardwareCapabilities | null): string {
  const outH = expectedRecordingHeight(config, hardware);
  const mbps = recordingBitrateLimitMbps(config.video, outH);
  const codec = config.video.codec === "hevc10_bit" ? "HEVC" : "AV1";
  const size =
    config.video.quality_tier === "custom"
      ? codec
      : `${recordingSizeLabel(outH)} ${config.video.fps} FPS ${codec}`;
  return `Up to ${mbps} Mbps (${size}): at most about ${formatBytes(
    bytesPerMinuteAtMbps(mbps)
  )} per minute. Busy scenes use the whole limit, calm ones less.`;
}

/** "1080p", "1440p", "1600p", "4K": a picture height as it is usually named. */
export function recordingSizeLabel(outH: number): string {
  return outH === 2160 ? "4K" : `${outH}p`;
}

/** The largest size one minute of recording can have at `mbps`, in bytes (video only). */
export function bytesPerMinuteAtMbps(mbps: number): number {
  return (mbps * 1_000_000 * 60) / 8;
}

export function estimateRingFootprintBytes(
  config: AppConfig,
  hardware: HardwareCapabilities | null
): number {
  const maxBitrateKbps =
    recordingBitrateLimitMbps(config.video, expectedRecordingHeight(config, hardware)) * 1000;
  const durationSecs = Math.min(
    MAX_REPLAY_DURATION_SECS,
    Math.max(MIN_REPLAY_DURATION_SECS, config.buffer.replay_duration_secs || 120)
  );
  const estBytes = durationSecs * (((maxBitrateKbps + 1024) * 1000) / 8);
  return Math.max(64 * 1024 * 1024, Math.floor((estBytes * 135) / 100));
}
