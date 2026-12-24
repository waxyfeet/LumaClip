// What the recording settings mean: bitrates, sizes, the length of the replay.
import type { AppConfig, EncoderMode, HardwareCapabilities, QualityTier } from "../types";
import { formatBytes } from "./format";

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
