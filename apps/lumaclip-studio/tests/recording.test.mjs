// Tests of what the settings for recording mean (src/utils/recording.ts). Run with `npm test`.
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { test } from "node:test";
import { loadTs } from "./load-ts.mjs";

const m = await loadTs("src/utils/recording.ts");
const eq = (actual, expected, label) => assert.strictEqual(actual, expected, label);
const same = (actual, expected, label) => assert.deepStrictEqual(actual, expected, label);

const video = (over) => ({
  resolution: "native",
  fps: 60,
  codec: "av110_bit",
  quality_tier: "balanced",
  custom_cq: 26,
  custom_max_bitrate_mbps: 32,
  monitor_index: 0,
  ...over,
});
const config = (v, buffer, audio) => ({
  video: video(v),
  buffer: { replay_duration_secs: 120, ...buffer },
  audio: {
    capture_game_track: true,
    capture_voice_track: true,
    capture_mic_track: true,
    capture_other_desktop_track: false,
    aac_bitrate_kbps: 192,
    ...audio,
  },
});

test("the bitrate limit of every quality step matches the recorder's table", () => {
  // The file the recorder's own test checks its table against
  // (crates/lumaclip-core/src/config.rs): a number changed on one side only fails here or there.
  const rows = JSON.parse(
    readFileSync(new URL("../../../crates/lumaclip-core/tests/data/recording-bitrates.json", import.meta.url), "utf8")
  );
  assert.ok(rows.length >= 48, "the table file has every step at every size, frame rate and codec");
  for (const r of rows) {
    const v = video({ fps: r.fps, codec: r.codec, custom_max_bitrate_mbps: r.custom_max_bitrate_mbps ?? 32 });
    eq(
      m.recordingBitrateLimitMbps(v, r.height, r.tier),
      r.max_mbps,
      `${r.tier} ${r.codec} ${r.height}p${r.fps}${r.tier === "custom" ? ` typed ${r.custom_max_bitrate_mbps}` : ""}`
    );
  }
  // Every step Settings offers is in the file, and nothing else is but the typed one.
  same(
    [...new Set(rows.map((r) => r.tier))].sort(),
    [...m.QUALITY_STEPS.map((s) => s.tier), "custom"].sort(),
    "the same steps on both sides"
  );
  same(m.QUALITY_STEPS.map((s) => s.tier), ["compact", "balanced", "archival", "maximum"], "smallest first");

  // Without a tier it is the chosen one.
  eq(m.recordingBitrateLimitMbps(video({ quality_tier: "maximum" }), 1440), 70, "chosen tier");
  // A name from another version is worked out like typed numbers instead of failing the screen.
  eq(m.recordingBitrateLimitMbps(video({ custom_max_bitrate_mbps: 40 }), 1440, "ultra"), 40, "unknown step name");
});

test("what a minute and a replay weigh", () => {
  const at4k = (tier) => m.recordingBitrateLimitMbps(video({ quality_tier: tier }), 2160);
  same(
    m.QUALITY_STEPS.map((s) => m.roughSize(m.bytesAtMbps(at4k(s.tier), 60))),
    ["157 MB", "229 MB", "393 MB", "715 MB"],
    "a minute at 2160p and 60 fps"
  );
  eq(m.roughSize(m.bytesAtMbps(at4k("balanced"), 120)), "458 MB", "2 minutes");
  eq(m.roughSize(m.bytesAtMbps(at4k("balanced"), 300)), "1.1 GB", "5 minutes");
});

test("sizes are said the way one says them", () => {
  const GB = 1024 ** 3;
  for (const [bytes, said] of [
    [0, "0 MB"],
    [1, "1 MB"],
    [458 * 1024 ** 2, "458 MB"],
    [999.6 * 1024 ** 2, "1 GB"],
    [1.12 * GB, "1.1 GB"],
    [2 * GB, "2 GB"],
    [9.96 * GB, "10 GB"],
    [37.6 * GB, "38 GB"],
    [1862.6 * GB, "1,863 GB"],
  ]) {
    eq(m.roughSize(bytes), said);
  }
});

test("lengths are said in minutes and seconds", () => {
  same(
    [15, 30, 60, 90, 120, 61, 1200].map(m.lengthName),
    ["15 seconds", "30 seconds", "1 minute", "1 minute 30 seconds", "2 minutes", "1 minute 1 second", "20 minutes"]
  );
});

test("the picture is as high as chosen, and never higher than the screen", () => {
  eq(m.recordingHeight(video(), 1440), 1440, "same as the game");
  eq(m.recordingHeight(video(), null), 2160, "unknown screen");
  eq(m.recordingHeight(video({ resolution: "p2160" }), 1440), 1440, "never above the screen");
  eq(m.recordingHeight(video({ resolution: "p1080" }), 1440), 1080, "the chosen size");
});

test("the screen is found by what it is, not by its place in the list", () => {
  const screens = [
    { id: "a", index: 0, height: 1440, primary: false },
    { id: "b", index: 1, height: 2160, primary: true },
  ];
  eq(m.chosenScreen({ monitor_id: "a", monitor_index: 1 }, screens).id, "a", "the id counts");
  eq(m.chosenScreen({ monitor_id: null, monitor_index: 0 }, screens).id, "a", "older settings: the place");
  eq(m.chosenScreen({ monitor_id: "gone", monitor_index: 0 }, screens).id, "b", "not connected: the main one");
  eq(m.chosenScreen({ monitor_id: null, monitor_index: 0 }, []), null, "none known");
});

test("the file of the replay has the size the recorder makes it", () => {
  // The recorder's own figures (see the comment at replayFileBytes): seconds x (kbps +
  // 1024) x 1.35. A screen with 1440 lines changes nothing for "Same as the game".
  eq(m.replayFileBytes(config()), 668_736_000, "normal settings, 2 minutes");
  eq(m.replayFileBytes(config({ resolution: "p1440" })), 425_736_000, "1440p, 2 minutes");
  eq(m.replayFileBytes(config({ quality_tier: "maximum" }, { replay_duration_secs: 1200 })), 20_457_360_000, "the largest at 60 fps");
  eq(m.replayFileBytes(config({ quality_tier: "compact", resolution: "p1080" }, { replay_duration_secs: 15 })), 64 * 1024 * 1024, "never under 64 MB");
});

test("in memory the replay takes what was recorded", () => {
  // 20 Mbps and three tracks of 192 kbps for 124 seconds.
  eq(Math.round(m.replayMemoryBytes(config(), 1440)), 318_928_000, "1440p, 2 minutes");
  const silent = { capture_game_track: false, capture_voice_track: false, capture_mic_track: false };
  eq(Math.round(m.replayMemoryBytes(config({}, {}, silent), 1440)), 310_000_000, "without sound");
});

test("a sound track gets one of the bitrates there are", () => {
  same([0, 96, 128, 150, 192, 256, 320].map(m.soundKbps), [96, 96, 128, 160, 192, 192, 192]);
  same(m.SOUND_KBPS.map(m.soundKbps), [...m.SOUND_KBPS], "the offered ones stay what they are");
});

test("where the picture comes from is written so that an older LumaClip can read it", () => {
  for (const { capture } of m.CAPTURES) {
    for (const before of ["wgc_game_window", "dxgi_monitor"]) {
      const written = video({ capture_mode: before, always_the_window: before === "wgc_game_window" });
      m.setCapture(written, capture);
      eq(m.captureOf(written), capture);
      // It takes a settings file with a third name in it for damaged.
      eq(written.capture_mode, capture === "screen" ? "dxgi_monitor" : "wgc_game_window");
    }
  }
  // Settings from before there was a choice.
  eq(m.captureOf(video({ capture_mode: "wgc_game_window" })), "automatic");
  eq(m.captureOf(video({ capture_mode: "dxgi_monitor" })), "screen");
});

test("what the recording gives way to is the game unless it was chosen otherwise", () => {
  // The names the recorder reads (EncoderMode in crates/lumaclip-core/src/config.rs).
  same(m.ENCODER_MODES.map((c) => c.mode), ["performance", "quality"], "the normal one first");
  for (const [saved, mode] of [
    [{}, "performance"],
    [{ encoder_mode: null }, "performance"],
    [{ encoder_mode: "ultra" }, "performance"],
    [{ encoder_mode: "quality" }, "quality"],
  ]) {
    eq(m.encoderModeOf(saved), mode, JSON.stringify(saved));
  }
});
