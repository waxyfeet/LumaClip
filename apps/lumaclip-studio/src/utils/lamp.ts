// Which picture the status light is. The tray draws the same six (tray.rs): they differ in
// shape, so that they can be told apart without colour.
import type { RecorderHealth } from "../types";

export type LampShape =
  /** Pictures arrive: ring and disc. */
  | "on"
  /** The game is gone, what it left can be saved: ring, dark disc. */
  | "closed"
  /** Nothing to record, or switched off: empty ring. */
  | "wait"
  /** Something is missing: broken ring with an exclamation mark. */
  | "part"
  /** Should record and does not: a square with a cross. */
  | "stop";

export interface LampPicture {
  shape: LampShape;
  /** How much of the ring is filled: what a save would really hold, 0 to 1. */
  fill: number;
}

export function lampPicture(
  health: Pick<RecorderHealth, "lamp" | "ready_secs" | "target_secs">
): LampPicture {
  const fill =
    health.target_secs > 0 ? Math.min(1, Math.max(0, health.ready_secs / health.target_secs)) : 0;
  switch (health.lamp) {
    case "recording":
    case "filling":
      return { shape: "on", fill };
    case "closed":
      return { shape: "closed", fill };
    case "missing":
      return { shape: "part", fill };
    case "stopped":
      return { shape: "stop", fill };
    default:
      return { shape: "wait", fill: 0 };
  }
}

/** Why there is nothing to save, in the words of the light where those say it. */
export function whyNothing({ lamp, title, line }: Pick<RecorderHealth, "lamp" | "title" | "line">): string {
  if (lamp === "waiting") return "There is nothing to save until a game runs";
  if (lamp === "filling") return "Recording has only just started: there is nothing to save yet";
  return `There is nothing to save. ${title}${line ? `: ${line}` : ""}`;
}
