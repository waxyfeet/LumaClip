export type VideoCodec = "av110_bit" | "hevc10_bit";
/** A Library clip's codec: a capture codec, or H.264 for a clip made by an SDR export. */
export type ClipCodec = VideoCodec | "h264";
export type CaptureMode = "wgc_game_window" | "dxgi_monitor";
export type ResolutionPreset = "native" | "p1080" | "p1440" | "p2160";
export type QualityTier = "compact" | "balanced" | "archival" | "custom";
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
  | { kind: "pipeline_error"; message: string };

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

export function estimateRingFootprintBytes(
  config: AppConfig,
  hardware: HardwareCapabilities | null
): number {
  const monH =
    hardware?.monitors.find((m) => m.monitor_index === config.video.monitor_index)?.height ?? 2160;
  let outH = monH;
  if (config.video.resolution === "p1080") outH = Math.min(monH, 1080);
  else if (config.video.resolution === "p1440") outH = Math.min(monH, 1440);
  else if (config.video.resolution === "p2160") outH = Math.min(monH, 2160);

  const isHighFps = config.video.fps >= 100;
  const hevcMult = config.video.codec === "hevc10_bit" ? 1.3 : 1.0;

  let baseMaxMbps: number;
  if (config.video.quality_tier === "compact") {
    baseMaxMbps =
      outH >= 2000
        ? isHighFps
          ? 33
          : 22
        : outH >= 1350
        ? isHighFps
          ? 21
          : 14
        : isHighFps
        ? 12
        : 8;
  } else if (config.video.quality_tier === "balanced") {
    baseMaxMbps =
      outH >= 2000
        ? isHighFps
          ? 48
          : 32
        : outH >= 1350
        ? isHighFps
          ? 30
          : 20
        : isHighFps
        ? 18
        : 12;
  } else if (config.video.quality_tier === "archival") {
    baseMaxMbps =
      outH >= 2000
        ? isHighFps
          ? 82
          : 55
        : outH >= 1350
        ? isHighFps
          ? 52
          : 35
        : isHighFps
        ? 33
        : 22;
  } else {
    baseMaxMbps = Math.min(200, Math.max(5, config.video.custom_max_bitrate_mbps));
  }

  const maxBitrateKbps = Math.round(Math.fround(baseMaxMbps * Math.fround(hevcMult))) * 1000;
  const durationSecs = Math.min(
    MAX_REPLAY_DURATION_SECS,
    Math.max(MIN_REPLAY_DURATION_SECS, config.buffer.replay_duration_secs || 120)
  );
  const estBytes = durationSecs * (((maxBitrateKbps + 1024) * 1000) / 8);
  return Math.max(64 * 1024 * 1024, Math.floor((estBytes * 135) / 100));
}
