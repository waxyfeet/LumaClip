// Where the clip goes. The last choice stays for the next clip, while the window lives.
import { library } from "../../state/library";
import { createStore } from "../../state/store";
import type { ClipEdit } from "../../types";
import { frameOfGame, shapeOf, withCrop } from "../../utils/edit";
import { cropApplies, ratioOf } from "../../utils/exports";
import type { OpenClip } from "../open";

export type Destination = "discord" | "shorts" | "youtube" | "file";

export const destination = createStore<Destination>("discord");

/** The step that made the picture tall for "Shorts", to take it back when nobody touched it. */
let turned: { before: ClipEdit; after: ClipEdit } | null = null;

export function makeTall({ session, clip }: OpenClip) {
  if (!cropApplies(clip.width, clip.height, ratioOf("ratio9x16"))) return;
  const before = session.now;
  session.change(withCrop(before, frameOfGame(library.get().clips, clip, "ratio9x16")));
  turned = { before, after: session.now };
}

export function goTo(to: Destination, open: OpenClip) {
  if (to === destination.get()) return;
  const { session } = open;
  destination.set(to);
  if (to === "shorts") {
    turned = null;
    if (shapeOf(session.now) !== "ratio9x16") makeTall(open);
    return;
  }
  const { now } = session;
  if (turned && now === turned.after) session.undo();
  // Something else was changed since, and the frame is still the one that came with it.
  else if (turned && now.options.crop === turned.after.options.crop) {
    session.change(withCrop(now, turned.before.options.crop ?? null));
  }
  turned = null;
}
