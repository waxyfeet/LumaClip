// What changes the recording itself. It asks first, and says what cannot be brought back.
import { begin } from "../../state/jobs";
import { ask } from "../../state/question";
import { useStore } from "../../state/store";
import type { JobRequest } from "../../types";
import { sameEdit } from "../../utils/edit";
import { losses } from "../losses";
import { useOpen, type OpenClip } from "../open";
import { destination } from "./destination";
import { isOtherPicture } from "./Files";

/** Nothing is changed: there is nothing that could take the place of the recording. */
export function useUntouched(): boolean {
  const { session } = useOpen();
  return useStore(session.edit, (e) => sameEdit(e, session.untouched));
}

/** The words for it, wherever it is offered. */
export const replaceNote = (untouched: boolean) => (untouched ? "Nothing is changed yet" : "Asks before it does");

/** Next to "Save the file": the same work, in the place of the recording. */
export function Replace() {
  const open = useOpen();
  const untouched = useUntouched();
  return (
    <button type="button" className="btn" disabled={untouched} title={replaceNote(untouched)} onClick={() => void replace(open)}>
      Replace the original
    </button>
  );
}

export async function replace(open: OpenClip) {
  const { clip, session } = open;
  const lost = losses(session.now, clip);
  // They stand right above the button.
  if (isOtherPicture(clip, session.now, destination.get())) {
    lost.push("The choices for a file (size, quality, colours) do not count here.");
  }
  const yes = await ask({
    title: "Replace the original?",
    text: `The recording is overwritten by what you see here. ${lost.join(" ")} This cannot be undone.`,
    yes: "Replace it",
    danger: true,
  });
  if (yes) {
    await onTheRecording(open, { kind: "replace_original", clip_id: clip.id, edit: session.now, keep_hdr: true });
  }
}

/** Windows does not let a file be replaced that is being read: the film is let go of first. */
export async function onTheRecording({ session, player }: OpenClip, request: JobRequest) {
  await session.save();
  const film = player.address;
  player.show(null);
  // Refused: nothing happens to the file, and the film comes back.
  if (!(await begin(request))) player.show(film);
}
