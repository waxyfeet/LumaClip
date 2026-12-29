// What LumaClip will do, in sentences whose parts can be changed. They say what is set and
// nothing else, so they are kept apart from the page and tested.
import { clipsRoot, lastName, listed } from "../settings/words";
import type { AppConfig, PreparedAudioLane } from "../types";
import { lengthName } from "../utils/recording";
import { laneName } from "../utils/sound";

export type PartId =
  | "length"
  | "place"
  | "size"
  | "fps"
  | "quality"
  | "sound"
  | "microphone"
  | "folder"
  | "limit"
  | "desktop"
  | "private"
  | "autostart"
  | "tell";

/** A piece of a sentence: words, or a part that can be changed. */
export type Piece = string | { id: PartId; text: string };

const SIZE: Record<string, string> = { p2160: "2160p", p1440: "1440p", p1080: "1080p" };
const QUALITY: Record<string, string> = {
  compact: "small files",
  balanced: "balanced quality",
  archival: "high quality",
  maximum: "the highest quality",
};

function soundText({ audio }: AppConfig): string {
  const tracks = [
    audio.capture_game_track && "the game",
    audio.capture_voice_track && "voice chat",
    audio.capture_mic_track && "my microphone",
    audio.capture_other_desktop_track && "all other sound",
  ].filter((track) => track !== false);
  return tracks.length > 1 ? `${listed(tracks)}, each on its own track` : `${tracks[0]} only`;
}

function tellText({ sounds, show_save_toast }: AppConfig): string {
  const ways = [sounds.enabled && "play a sound", show_save_toast && "show a notice"].filter((w) => w !== false);
  return `${listed(ways) || "say nothing"} when a clip is safe`;
}

/** What Windows says about the settings, which do not know it themselves. */
export interface Around {
  /** The name of the chosen microphone; null: whichever Windows uses. */
  microphone: string | null;
  /** It really starts with Windows. */
  startsWithWindows: boolean;
  /** Why old clips are deleted for good; null: they go to the Recycle Bin. */
  forGood: string | null;
}

export function sentences(config: AppConfig, { microphone, startsWithWindows, forGood }: Around): Piece[][] {
  const { video, audio, buffer } = config;
  const part = (id: PartId, text: string): Piece => ({ id, text });
  const hasSound =
    audio.capture_game_track ||
    audio.capture_voice_track ||
    audio.capture_mic_track ||
    audio.capture_other_desktop_track;
  const limit = buffer.max_unstarred_storage_gb;
  return [
    [
      "While I play, always keep ",
      part("length", lastName(buffer.replay_duration_secs)),
      " ",
      part("place", buffer.storage_mode === "ram_only" ? "in memory" : "on the disk"),
      ", at ",
      part("size", SIZE[video.resolution] ?? "the game's own size"),
      ", ",
      part("fps", `${video.fps} fps`),
      " and ",
      part("quality", QUALITY[video.quality_tier] ?? "my own numbers for quality"),
      ".",
    ],
    [
      ...(hasSound ? ["Record the sound of ", part("sound", soundText(config)), "."] : ["Record ", part("sound", "no sound"), "."]),
      ...(audio.capture_mic_track ? [" My microphone is ", part("microphone", microphone ?? "the one Windows uses"), "."] : []),
    ],
    [
      "Put clips in ",
      part("folder", clipsRoot(buffer.clips_dir)),
      ". ",
      part(
        "limit",
        limit > 0
          ? `Above ${limit.toLocaleString("en")} GB, ${
              forGood ? "delete the oldest ones without a star for good" : "move the oldest ones without a star to the Recycle Bin"
            }`
          : "Let them take as much room as they need"
      ),
      limit > 0 && forGood ? `, because ${forGood}.` : ".",
    ],
    [
      "Record ",
      part("desktop", video.allow_desktop_recording ? "games, and the desktop when no game runs" : "games only"),
      ", and ",
      part(
        "private",
        config.privacy.enabled
          ? "keep private windows out of my clips"
          : "treat private windows like all others"
      ),
      ".",
    ],
    [
      "Start ",
      part("autostart", startsWithWindows ? "with Windows" : "only when I open it"),
      ", and ",
      part("tell", tellText(config)),
      ".",
    ],
  ];
}

/** Below this a microphone has only heard the room: about 34 dB under the loudest there is. */
const HEARD = 0.02;

/** What the microphone's track of a clip holds. Null: nothing can be said about it. */
export function voiceIn(lanes: readonly PreparedAudioLane[]): "heard" | "silent" | null {
  const mic = lanes.find((lane) => laneName(lane.name) === "My microphone");
  if (!mic || mic.peaks.length === 0) return null;
  return mic.peaks.some((p) => p >= HEARD) ? "heard" : "silent";
}

/** "It works. 24 seconds, with your voice", as far as the clip itself says so. */
export const provenText = (ms: number, voice: "heard" | "silent" | null): string =>
  `It works. ${lengthName(Math.max(1, Math.round(ms / 1000)))}${voice === "heard" ? ", with your voice" : ""}`;
