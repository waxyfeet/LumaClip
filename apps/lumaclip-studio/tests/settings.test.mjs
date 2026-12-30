// Tests of what Settings is made from: the table of rows, the search, the normal values
// and the sentences. Run with `npm test`.
import assert from "node:assert/strict";
import { readFileSync, readdirSync } from "node:fs";
import { createRequire } from "node:module";
import { test } from "node:test";
import { loadTs } from "./load-ts.mjs";
import { loadWindow, openPage } from "./window.mjs";

const ts = createRequire(import.meta.url)("typescript");
const { PARTS, ROWS, WITHOUT_ROW, isRow } = await loadTs("src/settings/rows.ts");
const { findRows, findSettings } = await loadTs("src/settings/find.ts");
const normal = await loadTs("src/settings/normal.ts");
const words = await loadTs("src/settings/words.ts");
const start = await loadTs("src/start/sentences.ts");

const read = (path) => readFileSync(new URL(path, import.meta.url), "utf8");
const eq = (actual, expected, label) => assert.strictEqual(actual, expected, label);
const same = (actual, expected, label) => assert.deepStrictEqual(actual, expected, label);

/** Every setting there is: the paths of the `AppConfig` interface in src/types.ts. */
function everySetting() {
  const source = ts.createSourceFile("types.ts", read("../src/types.ts"), ts.ScriptTarget.Latest);
  const config = source.statements.find((s) => ts.isInterfaceDeclaration(s) && s.name.text === "AppConfig");
  const paths = (members, before) =>
    members.flatMap((m) =>
      ts.isTypeLiteralNode(m.type) ? paths([...m.type.members], `${before}${m.name.text}.`) : `${before}${m.name.text}`
    );
  return paths([...config.members], "");
}

/** The settings of a new install, with everything that has no normal value. */
const settings = (change = () => {}) => {
  const config = structuredClone(normal.NORMAL);
  Object.assign(config, { start_with_windows: false, onboarding_completed: true, game_profiles: {} });
  Object.assign(config.video, { monitor_index: 0, monitor_id: null, ignored_game_executables: [], forced_game_executables: [] });
  config.buffer.clips_dir = "D:\\Videos\\LumaClip";
  config.upload.discord_webhooks = [];
  change(config);
  return config;
};

test("every setting has one row, or a reason why it has none", () => {
  const all = everySetting();
  assert.ok(all.length > 50, `the interface was read (${all.length} settings)`);
  const inRows = ROWS.flatMap((r) => r.fields ?? []);
  same(inRows.filter((path) => !all.includes(path)), [], "rows name settings that exist");
  same(inRows.filter((path, i) => inRows.indexOf(path) !== i), [], "no setting is in two rows");
  same(all.filter((path) => !inRows.includes(path) && !(path in WITHOUT_ROW)), [], "none is forgotten");
  same(Object.keys(WITHOUT_ROW).filter((path) => !all.includes(path)), [], "the reasons are about real settings");
});

test("every row stands in a part and is drawn once", () => {
  const ids = ROWS.map((r) => r.id);
  eq(new Set(ids).size, ids.length, "ids are used once");
  same([...new Set(ROWS.map((r) => r.part))], PARTS.map((p) => p.id), "parts in their order, none empty");
  const screen = readdirSync(new URL("../src/settings", import.meta.url))
    .filter((name) => name.endsWith(".tsx"))
    .map((name) => read(`../src/settings/${name}`))
    .join("\n");
  // The six rows with a key are drawn from the list of actions.
  const drawn = (id) => screen.split(`id="${id}"`).length - 1;
  same(ids.filter((id) => !id.startsWith("key-") && drawn(id) !== 1), [], "rows of the table on the screen");
  eq(isRow("limit") && !isRow("limits") && !isRow(null), true);
  const keepIdx = ids.indexOf("keep-ready");
  eq(ROWS[keepIdx + 1]?.id, "replay-place", "replay-place follows keep-ready");
  eq(ROWS[keepIdx + 1]?.part, "recording", "replay-place lives in recording");
});

test("every row is found by its own name, before all others", () => {
  for (const row of ROWS) eq(findSettings(row.name)[0]?.row, row.id, row.name);
});

test("settings are found by the words people use for them", () => {
  for (const [query, row] of [
    ["mic", "microphone"],
    ["fps", "fps"],
    ["frame rate", "fps"],
    ["bitrate", "quality"],
    ["resolution", "picture-size"],
    ["4k", "picture-size"],
    ["length", "keep-ready"],
    ["webhook", "channels"],
    ["nitro", "discord-size"],
    ["folder", "clips-folder"],
    ["where clips", "clips-folder"],
    ["storage limit", "limit"],
    ["screenshot", "key-picture"],
    ["last 30", "key-save-30"],
    ["cursor", "pointer"],
    ["monitor", "screen"],
    ["codec", "format"],
    ["hdr original", "hdr-original"],
    ["incognito", "private"],
    ["password", "private"],
    ["ignore", "never"],
    ["teamspeak", "voice-chat"],
    ["spotify", "music"],
    ["autostart", "autostart"],
    ["notification", "notice"],
    ["volume", "sounds"],
    ["wizard", "first-start"],
    ["lost clips", "lost"],
    ["backup", "earlier"],
    ["not recorded", "always-games"],
  ]) {
    eq(findSettings(query)[0]?.row, row, query);
  }
  assert.ok(findRows("hotkeys").length === 6, "all keys, in the plural too");
});

test("every word counts, and nothing is found where nothing is", () => {
  same(findSettings("mic folder"), []);
  same(findSettings("shadowplay"), []);
  same(findSettings("  "), []);
  same(findSettings("clips folder").map((f) => f.row)[0], "clips-folder");
  for (const query of ["a", "s", "the", "record", "clip"]) {
    const found = findSettings(query);
    assert.ok(found.length > 0 && found.length <= 8, `${query}: ${found.length}`);
  }
});

test("the normal values are the recorder's own", () => {
  const rust = read("../../../crates/lumaclip-core/src/config.rs").replace(/\/\/.*$/gm, "");
  /** The body of one `impl Default for ...`. */
  const defaults = (name) => rust.split(`impl Default for ${name} {`)[1].split("\n}")[0];
  const field = (body, name) => new RegExp(`\\b${name}: ([^,\\n]+),`).exec(body)?.[1];
  for (const [struct, part, names] of [
    ["VideoConfig", "video", ["always_the_window", "fps", "custom_cq", "custom_max_bitrate_mbps", "zero_cuda_contention", "dual_nvenc_split_frame", "ten_bit_sdr", "capture_cursor", "allow_desktop_recording"]],
    ["AudioConfig", "audio", ["capture_game_track", "capture_voice_track", "capture_mic_track", "capture_other_desktop_track", "aac_bitrate_kbps", "auto_highlight_audio_spikes", "spike_threshold_db"]],
    ["SoundConfig", "sounds", ["enabled", "volume"]],
    ["PrivacyGuardConfig", "privacy", ["enabled"]],
    ["UploadConfig", "upload", ["default_discord_limit_mb", "default_discord_use_av1"]],
  ]) {
    for (const name of names) {
      eq(JSON.parse(field(defaults(struct), name)), normal.NORMAL[part][name], `${part}.${name}`);
    }
  }
  for (const [struct, name, list] of [
    ["AudioConfig", "voice_app_executables", normal.NORMAL.audio.voice_app_executables],
    ["PrivacyGuardConfig", "blocked_executables", normal.NORMAL.privacy.blocked_executables],
    ["PrivacyGuardConfig", "blocked_title_substrings", normal.NORMAL.privacy.blocked_title_substrings],
  ]) {
    const written = defaults(struct).split(`${name}: vec![`)[1].split("]")[0];
    same([...written.matchAll(/"([^"]+)"/g)].map((m) => m[1]), list, name);
  }
  const keys = defaults("HotkeyConfig");
  for (const [name, key] of Object.entries(normal.NORMAL.hotkeys)) {
    eq(/"([^"]+)"/.exec(field(keys, name))?.[1] ?? null, key, name);
  }
  eq(Number(/replay_duration_secs: (\d+)/.exec(rust)[1]), normal.NORMAL.buffer.replay_duration_secs, "length");
  eq(Number(/USUAL_STORAGE_LIMIT_GB: u32 = (\d+)/.exec(rust)[1]), normal.NORMAL.buffer.max_unstarred_storage_gb, "limit");
});

test("a row knows when it is not normal, and the way back", () => {
  const card = { supports_av1_10bit: true, supports_hevc_10bit: true };
  const unusual = (config, of = card) => ROWS.filter((r) => normal.isUnusual(r, config, of)).map((r) => r.id);
  same(unusual(settings()), [], "a new install");

  const changed = settings((c) => {
    c.video.fps = 120;
    c.video.quality_tier = "custom";
    c.audio.voice_app_executables.push("Mumble.exe");
    c.hotkeys.save_last_30 = "Alt+F11";
    c.buffer.ring_dir = "E:\\Buffer";
  });
  same(unusual(changed), ["replay-place", "fps", "quality", "voice-chat", "key-save-30"]);
  for (const row of ROWS) normal.backToNormal(row, changed, card);
  same(unusual(changed), []);

  // Written differently and still the same.
  const written = settings((c) => {
    c.audio.voice_app_executables = ["TEAMSPEAK.exe", "ts3client_win64.exe", "discord.exe", "DiscordCanary.exe", "DiscordPTB.EXE"];
    c.audio.aac_bitrate_kbps = 320;
    c.hotkeys.save_replay = "alt+f10";
    c.hotkeys.toggle_replay = "";
    c.video.custom_cq = 14;
    delete c.video.encoder_mode;
    c.ffmpeg_path = "";
  });
  same(unusual(written), [], "case, order, unused numbers, settings from an older version");

  // A card without AV1 records HEVC, and that is normal for it.
  const older = { supports_av1_10bit: false, supports_hevc_10bit: true };
  same(unusual(settings((c) => (c.video.codec = "hevc10_bit")), older), []);
  same(unusual(settings((c) => (c.video.codec = "hevc10_bit"))), ["format"]);

  // One row, two fields.
  same(unusual(settings((c) => (c.video.always_the_window = true))), ["capture"]);
  same(unusual(settings((c) => (c.video.capture_mode = "dxgi_monitor"))), ["capture"]);
});

test("changes are counted by row", () => {
  same(normal.changedRows(settings(), settings()), []);
  same(
    normal.changedRows(
      settings(),
      settings((c) => {
        c.privacy.enabled = false;
        c.privacy.blocked_executables = [];
        c.video.custom_cq = 20;
        c.buffer.clips_dir = "E:\\Clips";
      })
    ),
    ["clips-folder", "private"],
    "two settings of one row are one change, a number nobody uses is none"
  );
});

test("the folder is the one LumaClip really uses", () => {
  // The cases of `resolve_storage_layout` in crates/lumaclip-core/src/lib.rs.
  for (const [chosen, root] of [
    ["F:\\", "F:\\LumaClip"],
    ["F:\\LumaClip", "F:\\LumaClip"],
    ["F:\\lumaclip\\", "F:\\lumaclip"],
    ["D:\\Recordings", "D:\\Recordings\\LumaClip"],
    ["D:/Videos/LumaClip", "D:\\Videos\\LumaClip"],
    ["D:\\Videos\\LumaClip\\Clips", "D:\\Videos\\LumaClip"],
    ["\\\\nas\\clips", "\\\\nas\\clips\\LumaClip"],
  ]) {
    eq(words.clipsRoot(chosen), root, chosen);
  }
});

test("the sentence at the top is true for every combination", () => {
  const said = (change) => words.summary(settings(change)).map((p) => p.text).join("");
  eq(
    said(),
    "LumaClip keeps the last 2 minutes of your game, with voice chat and your microphone on tracks of their own, and puts clips in D:\\Videos\\LumaClip."
  );
  eq(
    said((c) => {
      c.buffer.replay_duration_secs = 60;
      c.video.allow_desktop_recording = true;
      c.audio.capture_voice_track = false;
      c.buffer.clips_dir = "E:\\";
    }),
    "LumaClip keeps the last minute of your game, or of the desktop when no game runs, with your microphone on a track of its own, and puts clips in E:\\LumaClip."
  );
  const sound = (game, voice, mic, other) =>
    said((c) => {
      Object.assign(c.audio, { capture_game_track: game, capture_voice_track: voice, capture_mic_track: mic, capture_other_desktop_track: other });
    }).match(/of your game, (.*), and puts/)[1];
  eq(sound(true, false, false, false), "with the sound of the game");
  eq(sound(true, true, true, true), "with voice chat, your microphone and all other sound on tracks of their own");
  eq(sound(false, false, true, false), "with your microphone but without the sound of the game");
  eq(sound(false, true, true, false), "with voice chat and your microphone on tracks of their own but without the sound of the game");
  eq(sound(false, false, false, false), "without sound");
  eq(
    said((c) => (c.replay_enabled = false)),
    "LumaClip keeps nothing of your game, because Instant Replay is off. Its clips are in D:\\Videos\\LumaClip."
  );
});

test("with voice chat off it is said where the friends can still be heard", () => {
  const said = (music, desktop, game = true) =>
    words.withoutVoiceChat(
      settings((c) => {
        Object.assign(c.audio, { capture_voice_track: false, capture_other_desktop_track: music, capture_game_track: game });
        c.video.allow_desktop_recording = desktop;
      })
    );
  eq(said(false, false), "Off: your friends are not in the clips");
  for (const desktop of [false, true]) assert.match(said(true, desktop), /^Off, but your friends' voices .* music and browser$/);
  eq(said(false, true), "Off: your friends are only in clips of the desktop");
  eq(said(false, true, false), "Off: your friends are not in the clips", "without the track that has the whole PC");
});

test("what waits for the next game is said before saving", () => {
  const ready = { ready_secs: 120, recording_secs: null };
  const said = (change, health = ready) => words.waitingText(settings(), settings(change), health);
  eq(
    said((c) => (c.buffer.replay_duration_secs = 300)),
    "The new length counts from the next game, so that the last 2:00 stay."
  );
  eq(
    said((c) => {
      c.video.resolution = "p1440";
      c.video.fps = 120;
    }, { ready_secs: 47.8, recording_secs: null }),
    "The new picture size and frame rate count from the next game, so that the last 0:47 stay."
  );
  eq(
    said((c) => (c.video.encoder_mode = "quality")),
    "What changes the recording counts from the next game, so that the last 2:00 stay."
  );
  eq(
    said((c) => (c.video.codec = "hevc10_bit"), { ready_secs: 0, recording_secs: 12 }),
    "The new video format counts from the next game, so that the recording under way stays whole."
  );
  eq(said((c) => (c.audio.capture_mic_track = false)), null, "counts at once");
  eq(said((c) => (c.video.fps = 120), { ready_secs: 0.4, recording_secs: null }), null, "nothing to lose");
});

test("an error of the program is shown at the row it is about", () => {
  for (const [text, row] of [
    ['The clips folder "Videos" must be a full path such as D:\\Clips.', "clips-folder"],
    ['The buffer folder "x" must be a full path such as E:\\Buffer.', "replay-place"],
    ['The FFmpeg location "x" must be a full path such as C:\\Tools\\ffmpeg.exe.', "ffmpeg"],
    ['Everything is saved, but Windows did not take the change to "Start with Windows": access denied', "autostart"],
    ["The disk is full.", null],
  ]) {
    eq(words.rowOfError(text), row, text);
  }
});

test("the foot names up to three changes and counts the rest", () => {
  eq(words.changesText([]), "");
  eq(words.changesText(["Quality"]), "1 change: Quality");
  eq(words.changesText(["Keep ready", "Quality", "Sounds"]), "3 changes: Keep ready, Quality and Sounds");
  eq(words.changesText(["Keep ready", "Quality", "Sounds", "Capture"]), "4 changes: Keep ready, Quality and 2 more");
});

test("only a lower limit, or a limit on another drive, can cost clips", () => {
  const at = (gb, clips_dir = "D:\\Clips") => ({ buffer: { max_unstarred_storage_gb: gb, clips_dir } });
  eq(words.mayTakeMore(at(50), at(25)), true);
  eq(words.mayTakeMore(at(0), at(500)), true, "from no limit to one");
  eq(words.mayTakeMore(at(50), at(0)), false);
  eq(words.mayTakeMore(at(50), at(50)), false);
  eq(words.mayTakeMore(at(25), at(50)), false);
  eq(words.mayTakeMore(at(50), at(50, "d:/Games")), false, "another folder on the same drive");
  eq(words.mayTakeMore(at(50), at(50, "E:\\Clips")), true);
  eq(words.mayTakeMore(at(50), at(0, "E:\\Clips")), false);
  eq(words.mayTakeMore(at(50, "\\\\nas\\clips"), at(50, "\\\\NAS\\Clips\\2026")), false);
  eq(words.mayTakeMore(at(50, "\\\\nas\\clips"), at(50, "\\\\nas\\films")), true);
});

test("a limit says what it costs, how the clips go and on which drive", () => {
  const GB = 1024 ** 3;
  const outlook = (over) => ({
    used_bytes: 60 * GB, starred_bytes: 0, cap_bytes: 100 * GB, room_for: 41, over_count: 0, over_bytes: 0,
    over_for_good: 0, for_good: null, elsewhere: 0, drive: "D:\\", ...over,
  });
  const said = (over) => words.limitText(outlook(over));
  eq(said(), "60 GB used, room for about 40 more. Then the oldest without a star goes to the Recycle Bin");
  eq(said({ room_for: 0 }), "60 GB used. With the next clip the oldest without a star goes to the Recycle Bin");
  eq(said({ cap_bytes: 0, elsewhere: 3 }), "60 GB used on D:. Nothing is deleted by itself");
  eq(
    said({ for_good: "no_bin" }),
    "60 GB used, room for about 40 more. Then the oldest without a star is deleted for good: that drive has no Recycle Bin"
  );
  const lower = { over_count: 5, over_bytes: 10 * GB, room_for: 0 };
  eq(said(lower), "With the next clip you save, 5 clips (10 GB) would go to the Recycle Bin. 60 GB used now");
  eq(
    said({ ...lower, for_good: "nearly_full", over_for_good: 5 }),
    "With the next clip you save, 5 clips (10 GB) would be deleted for good: the drive is nearly full. 60 GB used now"
  );

  const asked = (over) => words.limitQuestion(outlook({ ...lower, ...over }), 50);
  eq(asked().title, "Use at most 50 GB?");
  eq(asked().text, "With the next clip you save, the oldest 5 clips without a star (10 GB) go to the Recycle Bin. A star keeps a clip.");
  const forGood = asked({ elsewhere: 1, over_count: 1, over_for_good: 1, for_good: "no_bin" });
  eq(forGood.title, "Use at most 50 GB on D:?");
  eq(forGood.text, "With the next clip you save, the oldest clip without a star (10 GB) is deleted for good: that drive has no Recycle Bin. A star keeps a clip.");
});

test("the first start says what is set, and nothing else", () => {
  const said = (change, around) => {
    const config = structuredClone(normal.NORMAL);
    config.buffer.clips_dir = "D:\\Videos";
    change?.(config);
    return start
      .sentences(config, { microphone: null, startsWithWindows: true, forGood: null, ...around })
      .map((s) => s.map((p) => (typeof p === "string" ? p : p.text)).join(""));
  };
  same(said(), [
    "While I play, always keep the last 2 minutes on the disk, at the game's own size, 60 fps and balanced quality.",
    "Record the sound of the game, voice chat and my microphone, each on its own track. My microphone is the one Windows uses.",
    "Put clips in D:\\Videos\\LumaClip. Above 50 GB, move the oldest ones without a star to the Recycle Bin.",
    "Record games only, and keep private windows out of my clips.",
    "Start with Windows, and play a sound and show a notice when a clip is safe.",
  ]);
  const off = said(
    (c) => {
      Object.assign(c.audio, { capture_game_track: false, capture_voice_track: false, capture_mic_track: false });
      Object.assign(c, { show_save_toast: false });
      c.sounds.enabled = false;
      c.buffer.max_unstarred_storage_gb = 0;
      c.buffer.replay_duration_secs = 60;
    },
    { startsWithWindows: false, forGood: "that drive has no Recycle Bin" }
  );
  assert.match(off[0], /keep the last minute on the disk,/);
  const inRam = said((c) => {
    c.buffer.storage_mode = "ram_only";
  });
  assert.match(inRam[0], /keep the last 2 minutes in memory,/);
  const firstSentenceParts = start
    .sentences(settings((c) => (c.buffer.storage_mode = "ram_only")), {
      microphone: null,
      startsWithWindows: true,
      forGood: null,
    })[0]
    .filter((p) => typeof p !== "string");
  eq(firstSentenceParts.find((p) => p.id === "place")?.text, "in memory");
  eq(off[1], "Record no sound.");
  assert.match(off[2], /Let them take as much room as they need\.$/);
  eq(off[4], "Start only when I open it, and say nothing when a clip is safe.");
  const [, , room] = said(undefined, { forGood: "that drive has no Recycle Bin" });
  eq(room, "Put clips in D:\\Videos\\LumaClip. Above 50 GB, delete the oldest ones without a star for good, because that drive has no Recycle Bin.");
});

test("a voice is only named when the microphone's own track holds one", () => {
  const lane = (name, peak) => ({ track_index: 0, name, audio_url: "", peaks: [0, peak, 0] });
  eq(start.voiceIn([lane("Game", 0.9), lane("Microphone", 0.3)]), "heard");
  eq(start.voiceIn([lane("Game", 0.9), lane("Microphone", 0.004)]), "silent", "a quiet room");
  eq(start.voiceIn([lane("Game", 0.9)]), null);
  eq(start.voiceIn([{ ...lane("Mic", 0), peaks: [] }]), null, "not worked out");
  eq(start.provenText(24_300, "heard"), "It works. 24 seconds, with your voice");
  eq(start.provenText(24_300, "silent"), "It works. 24 seconds");
  eq(start.provenText(120_000, null), "It works. 2 minutes");
});

const answered = () => new Promise((go) => setImmediate(go));

function createMemoryStorage(initial = {}) {
  const map = new Map(Object.entries(initial));
  return {
    map,
    getItem: (k) => (map.has(k) ? map.get(k) : null),
    setItem: (k, v) => void map.set(k, String(v)),
    removeItem: (k) => void map.delete(k),
  };
}

async function openSettingsDialog({ part = null, row = null, storage, configEdit } = {}) {
  const page = openPage();
  document.body.children = [];
  document.getElementById = () => null;
  document.addEventListener = () => {};
  document.removeEventListener = () => {};
  const win = await loadWindow(`
    export { startKeys } from "./kit/keys";
    export { Settings, SETTINGS_MODE_KEY, readSettingsMode, writeSettingsMode } from "./settings/Settings";
    export { STORY_ROWS, isPartModifiedFromNormal, isStoryRowModified, modifiedStoryRows } from "./start/SentenceList";
    export { NORMAL } from "./settings/normal";
    export { config, hardware } from "./state/config";
    export { telemetry } from "./state/recorder";
    export { question } from "./state/question";
    export { toasts } from "./state/toasts";
  `);
  const stopKeys = win.startKeys();
  const cfg = structuredClone(win.NORMAL);
  Object.assign(cfg, { start_with_windows: false, onboarding_completed: true, game_profiles: {} });
  Object.assign(cfg.video, {
    monitor_index: 0,
    monitor_id: null,
    ignored_game_executables: [],
    forced_game_executables: [],
  });
  cfg.buffer.clips_dir = "D:\\Videos\\LumaClip";
  cfg.upload.discord_webhooks = [];
  configEdit?.(cfg);
  win.config.set(cfg);
  win.hardware.set({
    card: {
      gpu_name: "RTX 4070",
      supports_av1_10bit: true,
      supports_hevc_10bit: true,
      supports_split_frame: false,
      total_ram_bytes: 32 * 1024 ** 3,
      monitors: [],
    },
    problem: null,
  });
  win.telemetry.set({
    health: { lamp: "recording", ready_secs: 60, target_secs: 120, game: null, recording_secs: null, problems: [] },
    hotkey_warnings: [],
  });
  win.toasts.set([]);
  win.question.set(null);
  const local = storage ?? createMemoryStorage();
  Object.assign(window, { localStorage: local });
  page.answers = {
    get_config: () => win.config.get(),
    get_autostart: () => ({ on: false, blocked_by_windows: false }),
    list_monitors: () => [],
    list_audio_input_devices: () => [],
    get_storage_outlook: ({ capGb }) => ({
      used_bytes: 10 * 1024 ** 3,
      starred_bytes: 0,
      cap_bytes: capGb * 1024 ** 3,
      room_for: 40,
      next_ids: [],
      next_bytes: 0,
      over_count: 0,
      over_bytes: 0,
      over_for_good: 0,
      for_good: null,
      elsewhere: 0,
      drive: "D:\\",
      drive_free_bytes: 200 * 1024 ** 3,
    }),
    check_ffmpeg: () => ({ found: true, path: "C:\\ffmpeg.exe", version: "7.0" }),
  };
  const drawn = win.draw(win.Settings, { part, row });
  const settle = async () => {
    for (let i = 0; i < 6; i++) {
      await answered();
      drawn.again({ part, row });
    }
  };
  await settle();
  const leave = () => {
    drawn.leave();
    stopKeys();
  };
  return { ...drawn, leave, page, win, local, settle };
}

/** Simple was chosen before: without a choice, Settings opens in Advanced. */
const choseSimple = () => createMemoryStorage({ "lumaclip.settings.mode": "simple" });

test("Settings opens in Advanced without a saved choice and persists the mode toggle to localStorage", async () => {
  const local = createMemoryStorage();
  const s = await openSettingsDialog({ storage: local });
  const modeAttr = () => s.find("div").find((d) => d.props.className === "set-head")?.props["data-mode"];
  eq(s.win.SETTINGS_MODE_KEY, "lumaclip.settings.mode");
  eq(s.win.readSettingsMode(), "advanced");
  eq(modeAttr(), "advanced", "who updates finds the page that was there before");
  eq(local.getItem(s.win.SETTINGS_MODE_KEY), null, "nothing is saved before a choice");
  eq(s.find("input").filter((i) => i.props.type === "search").length, 1, "Advanced search input mounted");

  s.find("button", "Simple")[0].props.onClick();
  await s.settle();
  eq(modeAttr(), "simple");
  eq(local.getItem(s.win.SETTINGS_MODE_KEY), "simple");
  eq(s.find("button", "Find a setting").length, 1, "Find trigger shown in Simple mode");
  eq(s.find("div").filter((d) => d.props.className === "set-simple-row").length, 5, "5 Option A story rows");
  assert.ok(s.find("p").some((p) => p.props.className === "set-simple-meta num"), "live Replay telemetry shown");

  s.find("button", "Advanced")[0].props.onClick();
  await s.settle();
  eq(modeAttr(), "advanced");
  eq(local.getItem(s.win.SETTINGS_MODE_KEY), "advanced");
  s.leave();

  // Re-opening after choosing Simple starts in Simple mode.
  local.setItem("lumaclip.settings.mode", "simple");
  const reopened = await openSettingsDialog({ storage: local });
  eq(reopened.find("div").find((d) => d.props.className === "set-head")?.props["data-mode"], "simple");
  reopened.leave();

  // Missing or throwing localStorage falls back cleanly to "advanced".
  Object.assign(window, { localStorage: undefined });
  eq(reopened.win.readSettingsMode(), "advanced");
  reopened.win.writeSettingsMode("simple");
  Object.assign(window, {
    localStorage: {
      getItem() {
        throw new Error("blocked");
      },
      setItem() {
        throw new Error("blocked");
      },
    },
  });
  eq(reopened.win.readSettingsMode(), "advanced");
  reopened.win.writeSettingsMode("simple");
});

test("Find trigger and Ctrl+F auto-switch from Simple to Advanced and focus search", async () => {
  const s1 = await openSettingsDialog({ storage: choseSimple() });
  const modeAttr = (view) => view.find("div").find((d) => d.props.className === "set-head")?.props["data-mode"];
  eq(modeAttr(s1), "simple");
  s1.find("button", "Find a setting")[0].props.onClick();
  await s1.settle();
  eq(modeAttr(s1), "advanced", "clicking Find a setting switches to Advanced");
  eq(s1.local.getItem(s1.win.SETTINGS_MODE_KEY), "simple", "auto-switch does not overwrite saved preference");
  const searchInput1 = s1.find("input").find((i) => i.props.type === "search");
  assert.ok(searchInput1, "search input mounted after clicking Find a setting");
  s1.leave();

  const s2 = await openSettingsDialog({ storage: choseSimple() });
  eq(modeAttr(s2), "simple");
  // Trigger Ctrl+F via the window key dispatcher registered by `useKeys`.
  const prevented = s2.page.press("f", { ctrlKey: true });
  eq(prevented, true, "Ctrl+F handled by Settings");
  await s2.settle();
  eq(modeAttr(s2), "advanced", "Ctrl+F switches from Simple to Advanced");
  const searchInput2 = s2.find("input").find((i) => i.props.type === "search");
  assert.ok(searchInput2, "search input rendered after Ctrl+F");
  let focused = 0;
  let selected = 0;
  searchInput2.props.ref.current = {
    focus: () => focused++,
    select: () => selected++,
  };
  s2.page.press("f", { ctrlKey: true });
  await s2.settle();
  same([focused, selected], [1, 1], "Ctrl+F focuses and selects search input");
  s2.leave();

  // Switching to RAM mode displays live RAM telemetry line in Simple mode.
  const ram = await openSettingsDialog({
    storage: choseSimple(),
    configEdit: (c) => {
      c.buffer.storage_mode = "ram_only";
      c.buffer.replay_duration_secs = 120;
    },
  });
  const metaText = ram
    .find("p")
    .find((p) => p.props.className === "set-simple-meta num")
    ?.props.children;
  assert.match(String(metaText), /^RAM · up to .* of 32 GB memory · typically ~/);
  ram.leave();
});

test("deep-link and Advanced-only validation error auto-switch to Advanced", async () => {
  const local = choseSimple();
  const deep = await openSettingsDialog({ part: "sharing", row: "discord-size", storage: local });
  eq(deep.find("div").find((d) => d.props.className === "set-head")?.props["data-mode"], "advanced");
  eq(local.getItem("lumaclip.settings.mode"), "simple", "deep-link does not overwrite user mode preference");
  deep.leave();

  // Saving in Simple mode when an Advanced-only field (`ring_dir`) is invalid switches to Advanced.
  const invalid = await openSettingsDialog({
    storage: local,
    configEdit: (c) => {
      c.buffer.storage_mode = "disk_circular";
      c.buffer.ring_dir = "relative\\bad";
    },
  });
  eq(invalid.find("div").find((d) => d.props.className === "set-head")?.props["data-mode"], "simple");
  // Make a change in Simple mode so Save is enabled.
  invalid.find("button", "60 fps")[0].props.onClick();
  await invalid.settle();
  invalid.find("button", "120 fps")[0].props.onClick();
  await invalid.settle();
  invalid.find("button").find((b) => b.props.className === "btn main").props.onClick();
  await invalid.settle();
  eq(invalid.find("div").find((d) => d.props.className === "set-head")?.props["data-mode"], "advanced");
  invalid.leave();
});

test("modified-dot logic accurately flags story rows that differ from NORMAL defaults", async () => {
  const win = await loadWindow(`
    export { NORMAL } from "./settings/normal";
    export { isPartModifiedFromNormal, isStoryRowModified, modifiedStoryRows } from "./start/SentenceList";
  `);
  const base = (edit = () => {}) => {
    const c = structuredClone(win.NORMAL);
    Object.assign(c, { start_with_windows: true, onboarding_completed: true, game_profiles: {} });
    Object.assign(c.video, {
      monitor_index: 0,
      monitor_id: null,
      ignored_game_executables: [],
      forced_game_executables: [],
    });
    c.buffer.clips_dir = "E:\\Clips\\LumaClip";
    c.upload.discord_webhooks = [];
    edit(c);
    return c;
  };
  same(win.modifiedStoryRows(base()), [], "fresh NORMAL config has no modified rows");
  same(
    win.modifiedStoryRows(
      base((c) => {
        c.video.custom_cq = 14;
        c.privacy.blocked_executables = ["keepassxc.exe", "1password.exe", "bitwarden.exe", "keepass.exe"];
      })
    ),
    [],
    "unused custom numbers and case/order differences do not flag rows"
  );
  same(win.modifiedStoryRows(base((c) => (c.buffer.replay_duration_secs = 300))), ["replay"]);
  same(win.modifiedStoryRows(base((c) => (c.buffer.storage_mode = "ram_only"))), ["replay"]);
  same(win.modifiedStoryRows(base((c) => (c.buffer.ring_dir = "E:\\Buffer"))), ["replay"]);
  same(win.modifiedStoryRows(base((c) => (c.video.quality_tier = "custom"))), ["replay"]);
  same(win.modifiedStoryRows(base((c) => (c.audio.capture_mic_track = false))), ["sound"]);
  same(win.modifiedStoryRows(base((c) => (c.audio.mic_device_id = "mic-2"))), ["sound"]);
  eq(win.isPartModifiedFromNormal("microphone", base((c) => (c.audio.mic_device_id = "mic-2"))), true);
  eq(win.isPartModifiedFromNormal("sound", base((c) => (c.audio.mic_device_id = "mic-2"))), false);
  same(win.modifiedStoryRows(base((c) => (c.buffer.max_unstarred_storage_gb = 100))), ["storage"]);
  same(win.modifiedStoryRows(base((c) => (c.video.allow_desktop_recording = true))), ["privacy"]);
  same(win.modifiedStoryRows(base((c) => (c.privacy.blocked_executables.push("Enpass.exe")))), ["privacy"]);
  same(win.modifiedStoryRows(base((c) => (c.show_save_toast = false))), ["app"]);
  eq(win.isStoryRowModified("app", base((c) => (c.sounds.enabled = false))), true);
  eq(win.isPartModifiedFromNormal("folder", base()), false);
  eq(win.isPartModifiedFromNormal("autostart", base()), false);
});
