// Sentences made from the settings: what they add up to, and what happens after Save.
// They have to be true for every combination, so they are kept apart from the screen and tested.
import type { AppConfig, RecorderHealth } from "../types";
import { clock } from "../utils/format";
import { lengthName } from "../utils/recording";
import { waitsForNextGame } from "../utils/settings";
import { isSame } from "./normal";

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
    audio.capture_other_desktop_track && "music and browser",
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
    strong(`the last ${lengthName(config.buffer.replay_duration_secs).replace(/^1 (?=minute$)/, "")}`),
    plain(" of your game"),
    ...(config.video.allow_desktop_recording ? [plain(", or "), strong("of the desktop"), plain(" when no game runs")] : []),
    plain(", "),
    ...sound,
    plain(", and puts clips in "),
    strong(folder),
    plain("."),
  ];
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
