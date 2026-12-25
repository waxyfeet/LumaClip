// What the program makes for a clip only when somebody waits for it: the film for normal
// screens, and the sound tracks one by one. For a long recording either takes minutes, and
// takes from the game that runs meanwhile. So it is stopped when the last one who waited has
// left, and it rests while the window is out of sight in a game: it is begun again when the
// window is seen.
import { prepareEditorSound, preparePreviewFilm, stopMaking } from "../api";
import { gameRuns, telemetry } from "./recorder";

/** Who leaves only because a part of the window is drawn anew is back sooner than this. */
const LEFT_MS = 500;
/** Out of sight for a shorter time, as with Alt+Tab, stops nothing. */
const UNSEEN_MS = 5000;

interface Waiting<T> {
  got: (made: T) => void;
  failed: (why: unknown) => void;
}

interface Order<T> {
  waiting: Set<Waiting<T>>;
  begin: () => void;
  stop: () => void;
  /** Somebody has left. */
  left: () => void;
}

/** What somebody waits for, and what the program is still at. */
const orders = new Set<Pick<Order<unknown>, "begin" | "stop">>();
let rests = false;
let unseen: number | undefined;

function look() {
  if (document.hidden && gameRuns()) {
    unseen ??= window.setTimeout(() => {
      rests = true;
      for (const order of orders) order.stop();
    }, UNSEEN_MS);
    return;
  }
  window.clearTimeout(unseen);
  unseen = undefined;
  rests = false;
  for (const order of orders) order.begin();
}

let isLooking = false;
function startLooking() {
  if (isLooking) return;
  isLooking = true;
  document.addEventListener("visibilitychange", look);
  telemetry.subscribe(look);
}

function maker<T>(what: "film" | "sound", make: (clipId: string) => Promise<T>) {
  const byClip = new Map<string, Order<T>>();

  function newOrder(clipId: string): Order<T> {
    const waiting = new Set<Waiting<T>>();
    let now: "resting" | "being made" | "being stopped" = "resting";
    const end = (tell: (one: Waiting<T>) => void = () => undefined) => {
      byClip.delete(clipId);
      orders.delete(order);
      waiting.forEach(tell);
    };
    const order: Order<T> = {
      waiting,
      begin() {
        if (now !== "resting" || rests || waiting.size === 0) return;
        now = "being made";
        make(clipId).then(
          (made) => end((one) => one.got(made)),
          (why) => {
            if (now === "being made") return end((one) => one.failed(why));
            now = "resting";
            // Somebody may have come back while it was being stopped.
            if (waiting.size > 0) order.begin();
            else end();
          }
        );
      },
      stop() {
        if (now !== "being made") return;
        now = "being stopped";
        stopMaking(what, clipId).catch(console.error);
      },
      left() {
        if (waiting.size > 0 || byClip.get(clipId) !== order) return;
        if (now === "resting") end();
        else order.stop();
      },
    };
    byClip.set(clipId, order);
    orders.add(order);
    return order;
  }

  /**
   * Tells once, when it is made or cannot be made. Gives back how to say that nobody waits
   * here any more. All who wait for the same get the same.
   */
  return (clipId: string, got: (made: T) => void, failed: (why: unknown) => void): (() => void) => {
    const order = byClip.get(clipId) ?? newOrder(clipId);
    const me = { got, failed };
    order.waiting.add(me);
    startLooking();
    look();
    order.begin();
    return () => {
      order.waiting.delete(me);
      window.setTimeout(order.left, LEFT_MS);
    };
  };
}

export const waitForFilm = maker("film", preparePreviewFilm);
export const waitForSound = maker("sound", prepareEditorSound);
