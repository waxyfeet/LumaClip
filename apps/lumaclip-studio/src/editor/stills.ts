// Pictures of the clip exactly as friends get them, made by the exporter. The program
// makes one at a time, into one file, and a new question stops the one before it. So each
// picture is fetched here before the next one is asked for, and the large picture that the
// user looks at does not wait for small ones.
import { renderFriendStill } from "../api";
import type { ToneMapParams } from "../types";

interface Wish {
  clipId: string;
  atMs: number;
  tone: ToneMapParams;
  /** For the large picture. */
  first: boolean;
  signal: AbortSignal;
  done: (url: string) => void;
  failed: (reason: unknown) => void;
}

let running: Wish | null = null;
let waiting: Wish[] = [];

const given = () => new DOMException("Not needed any more", "AbortError");

/**
 * The address of the picture, for this window alone: call `URL.revokeObjectURL` when it is
 * not shown any more. `signal`: nobody waits for it any longer.
 */
export function friendStill(
  clipId: string,
  atMs: number,
  tone: ToneMapParams,
  signal: AbortSignal,
  first = false
): Promise<string> {
  return new Promise((done, failed) => {
    if (signal.aborted) return failed(given());
    const wish: Wish = { clipId, atMs: Math.round(atMs), tone, first, signal, done, failed };
    signal.addEventListener(
      "abort",
      () => {
        waiting = waiting.filter((w) => w !== wish);
        failed(given());
      },
      { once: true }
    );
    if (first) waiting.unshift(wish);
    else waiting.push(wish);
    look();
  });
}

function look() {
  const next = waiting[0];
  if (!next || (running && !running.signal.aborted && !next.first)) return;
  waiting = waiting.slice(1);
  void make(next);
}

async function make(wish: Wish) {
  running = wish;
  try {
    const url = await renderFriendStill(wish.clipId, wish.atMs, wish.tone);
    const answer = running === wish ? await fetch(url) : null;
    if (answer && !answer.ok) throw new Error("The picture was not there.");
    const picture = await answer?.blob();
    if (running !== wish) throw given();
    if (picture && !wish.signal.aborted) wish.done(URL.createObjectURL(picture));
  } catch (e) {
    // Another picture went first: this one is still wanted.
    if (running !== wish && !wish.first && !wish.signal.aborted) waiting.push(wish);
    else wish.failed(e);
  } finally {
    if (running === wish) running = null;
    if (!running) look();
  }
}
