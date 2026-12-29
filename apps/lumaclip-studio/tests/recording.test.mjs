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

test("RAM replay presets, typical estimate, and 120 second cap", () => {
  const GiB = 1024 ** 3;
  same([...m.RAM_REPLAY_PRESETS], [30, 60, 120]);
  same([...m.RAM_LENGTHS_SECS], [30, 60, 120]);
  eq(m.MAX_RAM_REPLAY_SECS, 120);

  const cfg = config();
  eq(Math.round(m.estimateRamBytes(cfg, 120, 1440)), Math.round(m.replayMemoryBytes(cfg, 1440)));
  // Typical = 60% of 20 Mbps + 3 * 192 kbps audio over 124 seconds.
  eq(Math.round(m.typicalReplayMemoryBytes(cfg, 1440)), 194_928_000);

  const roomy = m.evaluateRamBudget(cfg, 120, 1440, 64 * GiB);
  eq(roomy.effectiveMaxSecs, 120, "never exceeds 120 s even on 64 GiB");
  eq(roomy.isSoftWarning, false);
  eq(roomy.exceedsHardCap, false);
  eq(roomy.softWarning, null);
  eq(roomy.hardCapNotice, null);

  const handEdited = m.evaluateRamBudget(cfg, 300, 1440, 64 * GiB);
  eq(handEdited.effectiveMaxSecs, 120);
  assert.match(handEdited.hardCapNotice, /2 minutes/);
});

test("RAM safeguards enforce 15% soft warning and 25% hard cap", () => {
  const GiB = 1024 ** 3;
  const heavy = config({ resolution: "p2160", fps: 120, quality_tier: "maximum", codec: "hevc10_bit" });

  // 16 GiB with 4K120 Max HEVC (182 Mbps) at 120 s = ~2.83 GB (~16.5%): soft warning, not blocked.
  const warn16 = m.evaluateRamBudget(heavy, 120, 2160, 16 * GiB);
  eq(warn16.exceedsHardCap, false);
  eq(warn16.isSoftWarning, true);
  assert.match(warn16.softWarning, /Uses ~.*16 GB/);
  same(m.ramPresetOptions(heavy, 2160, 16 * GiB).map((p) => p.disabled), [false, false, false]);

  // 8 GiB with 1440p60 Balanced: < 15% usage, but < 16 GiB triggers low-RAM soft advisory.
  const lowRam = m.evaluateRamBudget(config(), 120, 1440, 8 * GiB);
  eq(lowRam.isLowTotalRam, true);
  eq(lowRam.isSoftWarning, true);
  eq(lowRam.exceedsHardCap, false);
  assert.match(lowRam.softWarning, /On the disk is recommended/);

  // 8 GiB with 4K120 Max HEVC: 120 s exceeds 25% (2 GiB), so 120 s is disabled and max is 90 s.
  const cap8 = m.evaluateRamBudget(heavy, 120, 2160, 8 * GiB);
  eq(cap8.exceedsHardCap, true);
  eq(cap8.effectiveMaxSecs, 90);
  assert.match(cap8.hardCapNotice, /over 25%/);
  same(m.ramPresetOptions(heavy, 2160, 8 * GiB).map((p) => p.disabled), [false, false, true]);

  // 4 GiB with Custom 200 Mbps + HEVC (260 Mbps): even 30 s exceeds 25% (1 GiB).
  const extreme = config({ quality_tier: "custom", custom_max_bitrate_mbps: 200, codec: "hevc10_bit" });
  const none4 = m.evaluateRamBudget(extreme, 30, 2160, 4 * GiB);
  eq(none4.noneFit, true);
  same(m.ramPresetOptions(extreme, 2160, 4 * GiB).map((p) => p.disabled), [true, true, true]);
  assert.match(none4.hardCapNotice, /Even 30 seconds/);

  // Unknown RAM (0 bytes) does not disable presets or emit false warnings.
  const unknown = m.evaluateRamBudget(extreme, 120, 2160, 0);
  eq(unknown.effectiveMaxSecs, 120);
  eq(unknown.isSoftWarning, false);
  eq(unknown.exceedsHardCap, false);
  same(m.ramPresetOptions(extreme, 2160, 0).map((p) => p.disabled), [false, false, false]);
});

test("switching disk and RAM auto-steps down and restores the prior disk duration", () => {
  const GiB = 1024 ** 3;
  const normalCfg = config();

  // Disk 5 min -> RAM on 64 GiB steps down to 2 min and remembers 300 s.
  const toRam = m.switchReplayStorageMode({
    fromMode: "disk_circular",
    toMode: "ram_only",
    currentDurationSecs: 300,
    rememberedDiskDurationSecs: null,
    config: normalCfg,
    screenHeight: 1440,
    totalRamBytes: 64 * GiB,
  });
  eq(toRam.nextMode, "ram_only");
  eq(toRam.nextDurationSecs, 120);
  eq(toRam.rememberedDiskDurationSecs, 300);
  assert.match(toRam.notice, /5 minutes.*2 minutes/);

  // Switching back RAM -> disk restores 300 s and clears state/notice.
  const toDisk = m.switchReplayStorageMode({
    fromMode: "ram_only",
    toMode: "disk_circular",
    currentDurationSecs: toRam.nextDurationSecs,
    rememberedDiskDurationSecs: toRam.rememberedDiskDurationSecs,
    config: normalCfg,
    screenHeight: 1440,
    totalRamBytes: 64 * GiB,
  });
  eq(toDisk.nextMode, "disk_circular");
  eq(toDisk.nextDurationSecs, 300);
  eq(toDisk.rememberedDiskDurationSecs, null);
  eq(toDisk.notice, null);

  // Disk 2 min -> RAM on 8 GiB with 4K120 Max HEVC steps down to highest safe preset (60 s).
  const heavy = config({ resolution: "p2160", fps: 120, quality_tier: "maximum", codec: "hevc10_bit" });
  const capped = m.switchReplayStorageMode({
    fromMode: "disk_circular",
    toMode: "ram_only",
    currentDurationSecs: 120,
    rememberedDiskDurationSecs: null,
    config: heavy,
    screenHeight: 2160,
    totalRamBytes: 8 * GiB,
  });
  eq(capped.nextDurationSecs, 60);
  eq(capped.rememberedDiskDurationSecs, 120);
  assert.match(capped.notice, /25% of your 8 GB/);

  // Disk 60 s -> RAM on 64 GiB needs no step-down.
  const fits = m.switchReplayStorageMode({
    fromMode: "disk_circular",
    toMode: "ram_only",
    currentDurationSecs: 60,
    rememberedDiskDurationSecs: null,
    config: normalCfg,
    screenHeight: 1440,
    totalRamBytes: 64 * GiB,
  });
  eq(fits.nextDurationSecs, 60);
  eq(fits.rememberedDiskDurationSecs, 60);
  eq(fits.notice, null);

  // Already-short 15 s RAM duration never steps up.
  const shortStay = m.safeRamDurationFor(normalCfg, 15, 1440, 64 * GiB);
  eq(shortStay.secs, 15);
  eq(shortStay.steppedDown, false);
});
