// What a setting normally is, which rows are set to something else, and the way back.
import type { AppConfig, HardwareCapabilities, VideoCodec } from "../types";
import { encoderModeOf, soundKbps } from "../utils/recording";
import { normalizeExeEntry } from "../utils/settings";
import { ROWS, type RowId, type SettingsRow } from "./rows";

type Part<T> = { [K in keyof T]?: T[K] extends object | undefined ? Partial<T[K]> : T[K] };

/**
 * What a new install starts with, for every setting that has a normal value. The same as
 * the `Default`s in crates/lumaclip-core/src/config.rs, which a test compares it with.
 */
export const NORMAL = {
  replay_enabled: true,
  show_save_toast: true,
  ffmpeg_path: null,
  video: {
    capture_mode: "wgc_game_window",
    always_the_window: false,
    resolution: "native",
    fps: 60,
    codec: "av110_bit",
    quality_tier: "balanced",
    custom_cq: 26,
    custom_max_bitrate_mbps: 32,
    encoder_mode: "performance",
    zero_cuda_contention: true,
    dual_nvenc_split_frame: true,
    ten_bit_sdr: true,
    capture_cursor: false,
    allow_desktop_recording: false,
  },
  audio: {
    capture_game_track: true,
    capture_voice_track: true,
    capture_mic_track: true,
    capture_other_desktop_track: false,
    voice_app_executables: ["Discord.exe", "DiscordPTB.exe", "DiscordCanary.exe", "ts3client_win64.exe", "TeamSpeak.exe"],
    mic_device_id: null,
    aac_bitrate_kbps: 192,
    auto_highlight_audio_spikes: true,
    spike_threshold_db: -6,
  },
  buffer: {
    storage_mode: "disk_circular",
    replay_duration_secs: 120,
    ring_dir: null,
    max_unstarred_storage_gb: 50,
  },
  hotkeys: {
    save_replay: "Alt+F10",
    save_last_30: null,
    drop_marker: "Alt+F9",
    toggle_manual_record: "Alt+F8",
    toggle_replay: null,
    take_screenshot: "Alt+F1",
  },
  sounds: { enabled: true, volume: 60 },
  screenshots: { keep_hdr_original: true },
  privacy: {
    enabled: true,
    blocked_executables: ["1Password.exe", "Bitwarden.exe", "KeePass.exe", "KeePassXC.exe"],
    blocked_title_substrings: ["InPrivate", "Incognito", "Private Browsing", "1Password", "Bitwarden"],
  },
  upload: { default_discord_limit_mb: 20, default_discord_use_av1: false },
} satisfies Part<AppConfig>;

/** The value at a path like "video.fps". */
export const valueAt = (config: object, path: string): unknown =>
  path.split(".").reduce<unknown>((at, key) => (at as Record<string, unknown> | undefined)?.[key], config);

export function setAt(draft: object, path: string, value: unknown) {
  const keys = path.split(".");
  const last = keys.pop() as string;
  const into = keys.reduce<Record<string, unknown>>(
    (at, key) => (at[key] ??= {}) as Record<string, unknown>,
    draft as Record<string, unknown>
  );
  into[last] = value;
}

/** Programs and words of a list, however they are written and in whatever order. */
const listed = (entries: unknown[]) => [...new Set(entries.map((e) => normalizeExeEntry(String(e))))].sort();

/** A setting in the one form that means the same as every other way to write it. */
function meaning(path: string, value: unknown): unknown {
  if (path === "audio.aac_bitrate_kbps") return soundKbps(Number(value));
  if (path === "video.encoder_mode") return encoderModeOf({ encoder_mode: value as string });
  if (path === "audio.spike_threshold_db") return Math.round(Number(value) * 10);
  if (Array.isArray(value)) return typeof value[0] === "object" ? value : listed(value);
  if (typeof value === "string") return path.startsWith("hotkeys.") ? value.trim().toLowerCase() || null : value || null;
  return value ?? null;
}

/** Whether a setting means the same in both. */
export const isSame = (path: string, a: AppConfig, b: AppConfig): boolean =>
  JSON.stringify(meaning(path, valueAt(a, path))) === JSON.stringify(meaning(path, valueAt(b, path)));

/** The best format this card can record; AV1 while it is not known. */
export const bestCodec = (card: HardwareCapabilities | null): VideoCodec =>
  card && !card.supports_av1_10bit && card.supports_hevc_10bit ? "hevc10_bit" : "av110_bit";

const normalFor = (card: HardwareCapabilities | null) =>
  ({ ...NORMAL, video: { ...NORMAL.video, codec: bestCodec(card) } }) as unknown as AppConfig;

/** The fields of a row that count: numbers of one's own only while they are used. */
function fieldsInUse(row: SettingsRow, config: AppConfig): readonly string[] {
  const fields = row.fields ?? [];
  return row.id === "quality" && config.video.quality_tier !== "custom"
    ? fields.filter((path) => path === "video.quality_tier")
    : fields;
}

/** Whether a row is set to something else than what it normally is. */
export const isUnusual = (row: SettingsRow, config: AppConfig, card: HardwareCapabilities | null): boolean =>
  row.normal !== undefined &&
  fieldsInUse(row, config).some((path) => !isSame(path, config, normalFor(card)));

/** Sets a row back to what it normally is. */
export function backToNormal(row: SettingsRow, draft: AppConfig, card: HardwareCapabilities | null) {
  for (const path of row.fields ?? []) {
    setAt(draft, path, structuredClone(valueAt(normalFor(card), path)));
  }
}

/** The rows whose settings differ between the two, in the order of Settings. */
export const changedRows = (before: AppConfig, after: AppConfig): RowId[] =>
  ROWS.filter((row: SettingsRow) =>
    [...new Set([...fieldsInUse(row, before), ...fieldsInUse(row, after)])].some(
      (path) => !isSame(path, before, after)
    )
  ).map((row) => row.id);
