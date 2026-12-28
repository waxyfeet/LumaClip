// What the settings for recording mean, in words and in figures: lengths, bitrates, sizes.
import type { AppConfig, EncoderMode, MonitorInfo, QualityTier, ResolutionPreset } from "../types";

type Video = AppConfig["video"];

export const MIN_REPLAY_DURATION_SECS = 15;
export const MAX_REPLAY_DURATION_SECS = 1200;

/** The lengths that are offered; any other between the two limits can be typed. */
export const LENGTHS_SECS: readonly number[] = [30, 60, 120, 300, 600, 1200];

/** "2 minutes", "45 seconds", "1 minute 30 seconds". */
export function lengthName(secs: number): string {
  const whole = Math.round(secs);
  const said = (n: number, one: string) => (n > 0 ? `${n} ${one}${n === 1 ? "" : "s"}` : "");
  return [said(Math.floor(whole / 60), "minute"), said(whole % 60, "second")].filter(Boolean).join(" ");
}

/** The picture sizes that are offered. */
export const PICTURE_SIZES: readonly { value: ResolutionPreset; name: string }[] = [
  { value: "native", name: "Same as the game" },
  { value: "p2160", name: "2160p" },
  { value: "p1440", name: "1440p" },
  { value: "p1080", name: "1080p" },
];

/** Frames per second that are offered. */
export const FRAME_RATES: readonly number[] = [60, 120];

/** The steps of quality that come with a bitrate limit of their own. */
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

/** The quality steps, smallest files first. */
export const QUALITY_STEPS: readonly { tier: QualityStep; name: string }[] = [
  { tier: "compact", name: "Small files" },
  { tier: "balanced", name: "Balanced" },
  { tier: "archival", name: "High" },
  { tier: "maximum", name: "Highest" },
];

export const MIN_CUSTOM_BITRATE_MBPS = 5;
export const MAX_CUSTOM_BITRATE_MBPS = 200;
/** The number behind a quality step, for who sets it by hand; a lower one is sharper. */
export const MIN_CUSTOM_CQ = 12;
export const MAX_CUSTOM_CQ = 40;

/** What the recording gives way to when the game needs the whole card, the normal one first. */
export const ENCODER_MODES: readonly { mode: EncoderMode; name: string; meaning: string }[] = [
  {
    mode: "performance",
    name: "Keep the game smooth",
    meaning: "Recording stays on a part of the card that games do not use. Very fast scenes come out a little softer.",
  },
  {
    mode: "quality",
    name: "Keep the recording sharp",
    meaning: "Recording also uses the part that draws your game: a game that needs the whole card can lose frames.",
  },
];

/**
 * The mode these settings ask for. Older settings have none and a later version may know
 * more: the recorder then keeps the game smooth (`encoder_mode_or_default` in
 * crates/lumaclip-core/src/config.rs), and so does this.
 */
export const encoderModeOf = (video: { encoder_mode?: string | null }): EncoderMode =>
  video.encoder_mode === "quality" ? "quality" : "performance";

export type Capture = "automatic" | "window" | "screen";

/** Where the picture of a game comes from, the normal way first. */
export const CAPTURES: readonly { capture: Capture; name: string; note: string; meaning: string }[] = [
  {
    capture: "automatic",
    name: "Automatic",
    note: "The game's window, or the screen while that costs the game less",
    meaning: "Costs the game least. While the mouse pointer shows, an overlay like Discord's can be in the picture",
  },
  {
    capture: "window",
    name: "The game's own window",
    note: "Nothing else is ever in the picture",
    meaning: "Records only the game, whatever lies beside it or on top of it",
  },
  {
    capture: "screen",
    name: "The whole screen",
    note: "For a game that stays black in your clips",
    meaning: "Records everything on the screen, messages that pop up too",
  },
];

/** The settings say it in two fields: an older LumaClip knows only the first of them. */
export const captureOf = (video: Pick<Video, "capture_mode" | "always_the_window">): Capture =>
  video.capture_mode === "dxgi_monitor" ? "screen" : video.always_the_window ? "window" : "automatic";

export function setCapture(video: Pick<Video, "capture_mode" | "always_the_window">, capture: Capture) {
  video.capture_mode = capture === "screen" ? "dxgi_monitor" : "wgc_game_window";
  video.always_the_window = capture === "window";
}

/** The screen the settings mean; the main one while the chosen one is not connected. */
export function chosenScreen(
  video: Pick<Video, "monitor_id" | "monitor_index">,
  screens: readonly MonitorInfo[]
): MonitorInfo | null {
  const chosen = video.monitor_id
    ? screens.find((s) => s.id === video.monitor_id)
    : screens.find((s) => s.index === video.monitor_index);
  return chosen ?? screens.find((s) => s.primary) ?? screens[0] ?? null;
}

/**
 * The height of the picture to expect: the chosen size, never more than the screen has.
 * "Same as the game" counts as the whole screen, and an unknown screen as 2160 lines.
 */
export function recordingHeight(video: Pick<Video, "resolution">, screenHeight: number | null): number {
  const most = screenHeight ?? 2160;
  if (video.resolution === "p1080") return Math.min(most, 1080);
  if (video.resolution === "p1440") return Math.min(most, 1440);
  if (video.resolution === "p2160") return Math.min(most, 2160);
  return most;
}

/**
 * The most a recording may use, in Mbps, with these video settings at picture height
 * `outH`; `tier` asks about another quality than the chosen one. HEVC gets 30 % more than
 * AV1 for the same picture, also with a typed limit, so there it is more than was typed.
 */
export function recordingBitrateLimitMbps(
  video: Pick<Video, "codec" | "fps" | "quality_tier" | "custom_max_bitrate_mbps">,
  outH: number,
  tier: QualityTier = video.quality_tier
): number {
  const hevcMult = video.codec === "hevc10_bit" ? 1.3 : 1.0;
  // A name that is not in the table (only "custom", unless the settings come from another
  // version) is worked out the way "custom" is.
  const limits = tier === "custom" ? undefined : QUALITY_STEP_LIMITS_MBPS[tier];
  const baseMaxMbps = limits
    ? limits[outH >= 2000 ? 2 : outH >= 1350 ? 1 : 0][video.fps >= 100 ? 1 : 0]
    : Math.min(MAX_CUSTOM_BITRATE_MBPS, Math.max(MIN_CUSTOM_BITRATE_MBPS, video.custom_max_bitrate_mbps));
  return Math.round(Math.fround(baseMaxMbps * Math.fround(hevcMult)));
}

/** The most the picture can take in `secs` seconds at a bitrate limit. Calm scenes take less. */
export const bytesAtMbps = (mbps: number, secs: number): number => (mbps * 1_000_000 * secs) / 8;

const wholeLength = (secs: number) =>
  Math.min(MAX_REPLAY_DURATION_SECS, Math.max(MIN_REPLAY_DURATION_SECS, secs || 120));

/**
 * The size of the file on the disk that the replay goes round in. It is made in one piece
 * when recording starts, for the largest picture there could be: "Same as the game" counts
 * as 2160 lines on every screen (`ring_bitrate_hint_kbps` in the recorder), and 35 % on
 * top of the bitrate limit are kept free (`open_split` in crates/lumaclip-buffer).
 */
export function replayFileBytes({ video, buffer }: Pick<AppConfig, "video" | "buffer">): number {
  const kbps = recordingBitrateLimitMbps(video, recordingHeight(video, null)) * 1000 + 1024;
  return Math.max(64 * 1024 * 1024, Math.floor((wholeLength(buffer.replay_duration_secs) * kbps * 1000 * 1.35) / 8));
}

/** The most memory the replay takes when it is kept there: what was recorded, and no more. */
export function replayMemoryBytes(
  { video, buffer, audio }: Pick<AppConfig, "video" | "buffer" | "audio">,
  screenHeight: number | null
): number {
  const tracks = [
    audio.capture_game_track,
    audio.capture_voice_track,
    audio.capture_mic_track,
    audio.capture_other_desktop_track,
  ].filter(Boolean).length;
  const mbps = recordingBitrateLimitMbps(video, recordingHeight(video, screenHeight));
  // A few seconds more than asked for: a replay starts at a whole picture.
  const secs = wholeLength(buffer.replay_duration_secs) + 4;
  return bytesAtMbps(mbps + (tracks * soundKbps(audio.aac_bitrate_kbps)) / 1000, secs);
}

/** The bitrates of a sound track that Windows' encoder can really do. */
export const SOUND_KBPS: readonly number[] = [96, 128, 160, 192];

/** The bitrate a saved number comes out as. Older versions offered more than there is. */
export const soundKbps = (saved: number): number =>
  saved <= 112 ? 96 : saved <= 144 ? 128 : saved <= 176 ? 160 : 192;

/** A size as one says it: "458 MB", "1.1 GB", "38 GB". */
export function roughSize(bytes: number): string {
  const mb = bytes / 1024 ** 2;
  if (mb < 999.5) return `${bytes > 0 ? Math.max(1, Math.round(mb)) : 0} MB`;
  const gb = mb / 1024;
  return `${gb < 9.95 ? gb.toFixed(1).replace(/\.0$/, "") : Math.round(gb).toLocaleString("en")} GB`;
}
