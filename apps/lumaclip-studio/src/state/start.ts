// Connects the window to the program: reads everything once, listens to what the program
// says, and asks the recorder how it is doing.
//
// The window can lie open behind a game or on a second screen, where every question and
// every redraw takes something from the game: it asks less often while it is not in front,
// and not at all while it is minimised.
import { onJobChanged, onLibraryReconciled, onRecorderEvent } from "../api";
import { startKeys } from "../kit/keys";
import type { RecorderUiEvent } from "../types";
import {
  forgetOldSaves,
  kindOfSavedClip,
  saveEnded,
  saveStarted,
  savedMessage,
  savesSeenInStatus,
} from "../utils/pendingSaves";
import { readConfig, readHardware } from "./config";
import { jobChanged, readJobs } from "./jobs";
import {
  cameIn,
  changeSaves,
  checkAfterStart,
  library,
  pictureReady,
  readMediaBase,
  readScreenshots,
  refreshLibrary,
  refreshOnReturn,
  sayKept,
  seen,
} from "./library";
import { readTelemetry } from "./recorder";
import { sayShotsKept } from "./shots";
import { toast } from "./toasts";
import { openShot, showStart, view } from "./view";

const IN_FRONT_MS = 1000;
const BEHIND_MS = 4000;

/** The window is what the user works with right now. */
export const isInFront = () => !document.hidden && document.hasFocus();

/** Asks how the recorder is doing, and catches up on saves the window did not hear of. */
async function askRecorder() {
  const now = await readTelemetry();
  if (!now) return;
  let missedEnds = 0;
  changeSaves((saves) => {
    const seen = savesSeenInStatus(saves, now.saves_in_progress ?? [], Date.now());
    missedEnds = seen.missedEnds;
    return forgetOldSaves(seen.pending, Date.now());
  });
  // Such a save may have made a clip.
  if (missedEnds > 0) void refreshLibrary();
}

export function hear(event: RecorderUiEvent) {
  switch (event.kind) {
    case "save_started":
      // The first sign that the key or button did something.
      changeSaves((s) => forgetOldSaves(saveStarted(s, event.save, Date.now()), Date.now()));
      break;
    case "save_ended":
      changeSaves((s) => saveEnded(s, event.save_id, event.clip_id, Date.now()));
      if (event.clip_id) cameIn(event.clip_id);
      break;
    case "replay_saved": {
      cameIn(event.clip_id);
      const kind = kindOfSavedClip(library.get().saves, event.clip_id) ?? "replay";
      toast(savedMessage(kind, event.game_name, event.duration_ms, event.notes), { key: "save" });
      void refreshLibrary();
      break;
    }
    case "nothing_to_save":
      toast(event.message, { bad: true, key: "save" });
      break;
    case "library_tidied":
      // Asks for the receipt as well, together with what nobody has read before.
      void refreshLibrary();
      break;
    case "clips_kept":
      sayKept(event.kept);
      break;
    case "thumbnail_ready":
      pictureReady(event.clip_id, event.thumbnail_path);
      break;
    case "screenshot_saved": {
      const { screenshot_id, game_name, is_hdr } = event;
      void readScreenshots();
      toast(`Screenshot saved: ${game_name}${is_hdr ? ", in HDR" : ""}`, {
        key: "shot",
        action: { label: "Show it", run: () => openShot(screenshot_id), leaves: true },
      });
      break;
    }
    case "screenshots_kept":
      sayShotsKept(event);
      break;
    case "marker_dropped":
      toast("Moment marked");
      break;
    case "manual_record_toggled":
      void askRecorder();
      toast(event.recording ? "Recording until you stop it" : "Recording stopped", { key: "record" });
      break;
    case "replay_toggled":
      void askRecorder();
      void readConfig().catch(console.error);
      break;
    case "status_changed":
      void askRecorder();
      break;
    case "pipeline_error":
      toast(event.message, { bad: true });
      break;
  }
}

/** Starts it all; the function it gives stops it again. */
export function startWindow(): () => void {
  let stopped = false;
  const stopKeys = startKeys();
  const listening = [
    onRecorderEvent(hear),
    onJobChanged(jobChanged),
    onLibraryReconciled(() => void refreshLibrary()),
  ];

  void readMediaBase().catch(console.error);
  void refreshLibrary().then(checkAfterStart);
  void readJobs();
  void readHardware();
  void readConfig()
    .then((config) => {
      if (!stopped && !config.onboarding_completed) showStart(true);
    })
    .catch(console.error);

  const stopLooking = view.subscribe(() => {
    const { screen } = view.get();
    if (screen.name === "editor") seen([screen.clipId]);
  });

  let lastAsked = 0;
  const ask = () => {
    lastAsked = Date.now();
    void askRecorder();
  };
  ask();
  const timer = window.setInterval(() => {
    if (document.hidden) return;
    if (isInFront() || Date.now() - lastAsked >= BEHIND_MS) ask();
  }, IN_FRONT_MS);

  const returned = () => {
    if (!isInFront()) return;
    ask();
    if (view.get().screen.name === "library") refreshOnReturn();
  };
  // Leaving a full-screen game can leave the window blank until something moves in it.
  const wakeUp = () => {
    document.documentElement.style.transform = "translateZ(0)";
    window.requestAnimationFrame(() => {
      document.documentElement.style.transform = "";
    });
    returned();
  };
  document.addEventListener("visibilitychange", returned);
  window.addEventListener("focus", wakeUp);

  return () => {
    stopped = true;
    stopKeys();
    stopLooking();
    window.clearInterval(timer);
    document.removeEventListener("visibilitychange", returned);
    window.removeEventListener("focus", wakeUp);
    for (const l of listening) void l.then((stop) => stop());
  };
}
