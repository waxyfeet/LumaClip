// Sentences made from the settings: what they add up to, and what happens after Save.
// They have to be true for every combination, so they are kept apart from the screen and tested.
import { howTheyGo, onDrive } from "../library/words";
import type { AppConfig, RecorderHealth, StorageOutlook } from "../types";
import { about, clock, count } from "../utils/format";
import { lengthName, roughSize } from "../utils/recording";
import { waitsForNextGame } from "../utils/settings";
import { isSame } from "./normal";
import type { RowId } from "./rows";

/** A piece of a sentence; the strong ones are what was chosen. */
export interface Piece {
  text: string;
  strong: boolean;
}

/** "a", "a and b", "a, b and c". */
export const listed = (items: readonly string[]): string =>
  items.length < 2 ? (items[0] ?? "") : `${items.slice(0, -1).join(", ")} and ${items.at(-1)}`;

/**
 * The folder LumaClip works in for a chosen one: a "LumaClip" inside it, unless it is one
 * already (`resolve_storage_layout` in crates/lumaclip-core/src/lib.rs).
 */
export function clipsRoot(chosen: string): string {
  const path = chosen.trim().replace(/\//g, "\\").replace(/(?<!:)\\+$/, "");
  const parts = path.split("\\").filter(Boolean);
  const [parent, last] = [parts.at(-2)?.toLowerCase(), parts.at(-1)?.toLowerCase()];
  if (parent === "lumaclip" && ["clips", "exports", "screenshots"].includes(last ?? "")) {
    return clipsRoot(path.slice(0, path.lastIndexOf("\\")));
  }
  return last === "lumaclip" ? path : `${path.replace(/\\$/, "")}\\LumaClip`;
}

/** "the last 2 minutes", "the last minute". */
export const lastName = (secs: number): string => `the last ${lengthName(secs).replace(/^1 (?=minute$)/, "")}`;

/** What the settings add up to, in one sentence. */
export function summary(config: AppConfig): Piece[] {
  const plain = (text: string): Piece => ({ text, strong: false });
  const strong = (text: string): Piece => ({ text, strong: true });
  const folder = clipsRoot(config.buffer.clips_dir);
  if (!config.replay_enabled) {
    return [
      plain("LumaClip keeps "),
      strong("nothing of your game"),
      plain(", because Instant Replay is off. Its clips are in "),
      strong(folder),
      plain("."),
    ];
  }

  const { audio } = config;
  const extra = [
    audio.capture_voice_track && "voice chat",
    audio.capture_mic_track && "your microphone",
    audio.capture_other_desktop_track && "all other sound",
  ].filter((track) => track !== false);
  const own = extra.length > 1 ? " on tracks of their own" : " on a track of its own";
  const sound = audio.capture_game_track
    ? extra.length > 0
      ? [plain("with "), strong(listed(extra)), plain(own)]
      : [plain("with "), strong("the sound of the game")]
    : extra.length > 0
      ? [plain("with "), strong(listed(extra)), plain(`${extra.length > 1 ? own : ""} but `), strong("without the sound of the game")]
      : [strong("without sound")];

  return [
    plain("LumaClip keeps "),
    strong(lastName(config.buffer.replay_duration_secs)),
    plain(" of your game"),
    ...(config.video.allow_desktop_recording ? [plain(", or "), strong("of the desktop"), plain(" when no game runs")] : []),
    plain(", "),
    ...sound,
    plain(", and puts clips in "),
    strong(folder),
    plain("."),
  ];
}

/** Said while voice chat is not recorded: another track can still have the friends in it. */
export function withoutVoiceChat({ audio, video }: AppConfig): string {
  if (audio.capture_other_desktop_track) return "Off, but your friends' voices are in the track with music and browser";
  return video.allow_desktop_recording && audio.capture_game_track
    ? "Off: your friends are only in clips of the desktop"
    : "Off: your friends are not in the clips";
}

/** What the recorder only changes with the next game, as one calls it. */
const LATER: readonly { paths: readonly string[]; name: string }[] = [
  { paths: ["buffer.replay_duration_secs"], name: "length" },
  { paths: ["video.resolution"], name: "picture size" },
  { paths: ["video.fps"], name: "frame rate" },
  { paths: ["video.quality_tier", "video.custom_cq", "video.custom_max_bitrate_mbps"], name: "quality" },
  { paths: ["video.codec", "video.ten_bit_sdr"], name: "video format" },
  { paths: ["buffer.storage_mode", "buffer.ring_dir"], name: "place for the replay" },
];

/**
 * Said before saving when a change would empty the replay: the recorder makes it with the
 * next game. Null: everything counts at once, or there is nothing that could be lost.
 */
export function waitingText(
  before: AppConfig,
  after: AppConfig,
  health: Pick<RecorderHealth, "ready_secs" | "recording_secs">
): string | null {
  const ready = Math.floor(health.ready_secs);
  const isUnderWay = health.recording_secs !== null;
  if (!waitsForNextGame(before, after) || (ready < 1 && !isUnderWay)) return null;
  const names = LATER.filter((l) => l.paths.some((p) => !isSame(p, before, after))).map((l) => l.name);
  const what =
    names.length === 0 || names.length > 3
      ? "What changes the recording counts"
      : `The new ${listed(names)} ${names.length > 1 ? "count" : "counts"}`;
  const kept = isUnderWay ? "the recording under way stays whole" : `the last ${clock(ready * 1000)} stay`;
  return `${what} from the next game, so that ${kept}.`;
}

/** Starting the recorder anew now would empty what it keeps of a game, or cut a recording short. */
export const mayNotStartAgain = ({ game, recording_secs }: Pick<RecorderHealth, "game" | "recording_secs">): boolean =>
  game !== null || recording_secs !== null;

/** The row an error of the program is about, by what it names. Null: none in particular. */
export function rowOfError(text: string): RowId | null {
  if (/start with windows/i.test(text)) return "autostart";
  if (/clips folder/i.test(text)) return "clips-folder";
  if (/(buffer|replay) folder/i.test(text)) return "replay-place";
  return /ffmpeg/i.test(text) ? "ffmpeg" : null;
}

/** "3 changes: Keep ready, Quality and Sounds"; from the fourth on they are only counted. */
export function changesText(names: readonly string[]): string {
  const shown = names.length > 3 ? [...names.slice(0, 2), `${names.length - 2} more`] : names;
  return names.length === 0 ? "" : `${count(names.length, "change")}: ${listed(shown)}`;
}

/** "38 GB used, room for about 40 more", or what a lower limit costs. */
export function limitText(outlook: StorageOutlook): string {
  const { cap_bytes, starred_bytes, room_for, over_count: n, over_bytes } = outlook;
  const used = `${roughSize(outlook.used_bytes)} used${onDrive(outlook)}`;
  const withStars =
    starred_bytes > 0 ? `${used}, and ${roughSize(starred_bytes)} by starred clips, which never go and do not count` : used;
  if (cap_bytes === 0) return `${withStars}. Nothing is deleted by itself`;
  if (n > 0) {
    return `With the next clip you save, ${count(n, "clip")} (${roughSize(over_bytes)}) ${howTheyGo(outlook, "would go")}. ${used} now`;
  }
  if (room_for === null) return withStars;
  const then = `the oldest without a star ${howTheyGo(outlook, "goes")}`;
  return room_for > 0
    ? `${used}, room for about ${about(room_for).toLocaleString("en")} more. Then ${then}`
    : `${withStars}. With the next clip ${then}`;
}

/** Asked before the settings are saved when clips go because of them. */
export function limitQuestion(outlook: StorageOutlook, gb: number) {
  const n = outlook.over_count;
  const limit = `Use at most ${gb.toLocaleString("en")} GB${onDrive(outlook)}`;
  const which = n === 1 ? "oldest clip" : `oldest ${n.toLocaleString("en")} clips`;
  return {
    title: `${limit}?`,
    text: `With the next clip you save, the ${which} without a star (${roughSize(outlook.over_bytes)}) ${howTheyGo(outlook, n === 1 ? "goes" : "go")}. A star keeps a clip.`,
    yes: limit,
    danger: true,
  };
}

/** "d:", "\\\\nas\\clips": the drive or share that clips are on with this folder. */
const driveOf = (folder: string) => /^([a-z]:|\\\\[^\\]+\\[^\\]+)/.exec(clipsRoot(folder).toLowerCase())?.[0];

/**
 * Whether the storage rule may take clips that it left alone until now: there is less room
 * for them (0 is no limit), or it is about another drive.
 */
export function mayTakeMore({ buffer: before }: AppConfig, { buffer: after }: AppConfig): boolean {
  const [was, now] = [before, after].map((b) => b.max_unstarred_storage_gb);
  return now > 0 && (was === 0 || now < was || driveOf(before.clips_dir) !== driveOf(after.clips_dir));
}
