// What the recorder says about itself. Its state in words comes ready-made in `health`
// (decided in one place, for the tray and this window alike): show `title`, `line` and
// the problems as they are, and do not work out a state from the other figures.
import {
  getTelemetry,
  markMoment,
  pauseUntilNextGame,
  restartRecorder,
  saveReplay,
  setPaused,
  setReplayEnabled,
  takePicture,
  toggleRecording,
} from "../api";
import type { DaemonTelemetry, RecorderHealth } from "../types";
import { createStore, useStore } from "./store";
import { sentence, toast, toastError } from "./toasts";

const UNKNOWN: RecorderHealth = {
  lamp: "waiting",
  ready_secs: 0,
  target_secs: 0,
  game: null,
  frames_arrive: false,
  recording_secs: null,
  problems: [],
  title: "LumaClip",
  line: "",
};

/** Null until the recorder has answered once. */
export const telemetry = createStore<DaemonTelemetry | null>(null);

/** The state in words. Drawn again only when it changes, not with every question. */
export const useHealth = () => useStore(telemetry, (t) => t?.health ?? UNKNOWN);

/** Something is being recorded for a game right now. */
export const isRecording = (health: RecorderHealth) =>
  health.lamp === "filling" || health.lamp === "recording" || health.lamp === "missing";

/** A game is running, recorded or not. What can wait should not take from it. */
export const gameRuns = (): boolean => {
  const health = telemetry.get()?.health;
  return health !== undefined && health.game !== null && health.lamp !== "closed";
};

let asking = false;

/** Asks the recorder. A question that is still open is not asked twice. */
export async function readTelemetry(): Promise<DaemonTelemetry | null> {
  if (asking) return null;
  asking = true;
  try {
    const now = await getTelemetry();
    const before = telemetry.get()?.health;
    if (before && JSON.stringify(before) === JSON.stringify(now.health)) now.health = before;
    telemetry.set(now);
    return now;
  } catch (e) {
    console.error(e);
    return null;
  } finally {
    asking = false;
  }
}

// What the buttons do. The first sign that a save is under way, and its end, come as
// events (`start.ts`), the same way as for the key.

/** `secs`: only the last seconds. Tells its own failure. */
export async function saveNow(secs: number | null = null): Promise<string | null> {
  try {
    return await saveReplay(secs);
  } catch (e) {
    toast(sentence(e), { bad: true, key: "save" });
    return null;
  }
}

async function tell(what: Promise<void>, failed: string) {
  try {
    await what;
  } catch (e) {
    toastError(failed, e);
  } finally {
    void readTelemetry();
  }
}

export const mark = () => tell(markMoment(), "The moment was not marked");
export const picture = () => tell(takePicture(), "No screenshot was taken");
export const recordOrStop = () => tell(toggleRecording(), "Recording did not start");
export const pause = (paused: boolean) =>
  tell(setPaused(paused), paused ? "Not paused" : "Still paused");
export const offUntilNextGame = () => tell(pauseUntilNextGame(), "Still recording");
export const switchReplay = (on: boolean) =>
  tell(setReplayEnabled(on), on ? "Instant Replay did not start" : "Instant Replay is still on");
export const startRecorderAgain = () => tell(restartRecorder(), "The recorder did not start again");
