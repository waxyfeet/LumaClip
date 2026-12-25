// "More": what is not sending. Whatever changes the recording itself asks first, and says
// what cannot be brought back.
import { useRef, useState } from "react";
import { copyFrame, setOpenClip, showInFolder } from "../../api";
import { Dialog } from "../../kit/Dialog";
import { Icon } from "../../kit/icons";
import { Menu } from "../../kit/Popover";
import { begin } from "../../state/jobs";
import { removeClips, setMoment } from "../../state/library";
import { ask } from "../../state/question";
import { useStore } from "../../state/store";
import { sentence, toast, toastError } from "../../state/toasts";
import { openLibrary } from "../../state/view";
import type { JobRequest, ShrinkStrength } from "../../types";
import { sameEdit } from "../../utils/edit";
import { formatBytes } from "../../utils/format";
import { keptBeforeStart, losses } from "../losses";
import { clipNow, useOpen, type OpenClip } from "../open";

export function More() {
  const open = useOpen();
  const { clip, session, player } = open;
  const button = useRef<HTMLButtonElement>(null);
  const [shown, setShown] = useState<"menu" | "smaller" | null>(null);
  const untouched = useStore(session.edit, (e) => sameEdit(e, session.untouched));
  const kept = useStore(session.edit, (e) => keptBeforeStart(e, clip));
  return (
    <>
      <button ref={button} type="button" className="btn" aria-haspopup="menu" aria-expanded={shown === "menu"} onClick={() => setShown(shown ? null : "menu")}>
        More
        <Icon name="down" size={14} />
      </button>
      {shown === "menu" && (
        <Menu
          anchor={button}
          align="right"
          label="More"
          // The choice may have opened something of its own.
          onClose={() => setShown((s) => (s === "menu" ? null : s))}
          items={[
            {
              label: "Save as a clip of its own",
              icon: "film",
              note: `In the Library, HDR and sound tracks as they are${kept && `. ${kept}`}`,
              run: () => void begin({ kind: "save_as_clip", clip_id: clip.id, edit: session.now, keep_hdr: true }),
            },
            {
              label: "Copy this picture",
              icon: "camera",
              run: () => void copyPicture(open),
            },
            {
              label: "Show this moment in the Library",
              icon: "mark",
              note: "As the picture of the clip",
              run: () => void showMoment(open),
            },
            {
              label: "Show in folder",
              icon: "folder",
              run: () => void showInFolder(clip.file_path).catch((e) => toastError("Not shown", e)),
            },
            null,
            {
              label: "Start over",
              icon: "undo",
              note: "Takes back everything you did here",
              disabled: untouched,
              run: () => session.startOver(),
            },
            {
              label: "Replace the original",
              icon: "warning",
              note: untouched ? "Nothing is changed yet" : "Asks before it does",
              disabled: untouched,
              run: () => void replace(open),
            },
            {
              label: "Make the recording smaller",
              icon: "arrowDown",
              note: "All of it, without your changes",
              run: () => setShown("smaller"),
            },
            {
              label: "Delete",
              icon: "bin",
              run: () => void remove(open),
            },
          ]}
        />
      )}
      {shown === "smaller" && <Smaller onClose={() => setShown(null)} />}
    </>
  );
}

async function copyPicture({ clip, session, player }: OpenClip) {
  const { tone, options } = session.now;
  toast("Copying the picture", { key: "picture" });
  try {
    await copyFrame(clip.id, player.at.get(), tone, options.crop ?? null);
    toast("The picture is copied. Press Ctrl+V where you want it.", { key: "picture" });
  } catch (e) {
    toast(`The picture was not copied: ${sentence(e)}`, { key: "picture", bad: true });
  }
}

async function showMoment({ clip, player }: OpenClip) {
  const ms = player.at.get();
  await setMoment(clipNow(clip), ms);
  // A failure has been told by then.
  if (clipNow(clip).moment_ms === ms) toast("The Library shows this moment now.");
}

async function replace(open: OpenClip) {
  const { clip, session } = open;
  const yes = await ask({
    title: "Replace the original?",
    text: `The recording is overwritten by what you see here. ${losses(session.now, clip).join(" ")} This cannot be undone.`,
    yes: "Replace it",
    danger: true,
  });
  if (yes) {
    await onTheRecording(open, { kind: "replace_original", clip_id: clip.id, edit: session.now, keep_hdr: true });
  }
}

/** Windows does not let a file be replaced that is being read: the film is let go of first. */
async function onTheRecording({ session, player }: OpenClip, request: JobRequest) {
  await session.save();
  const film = player.address;
  player.show(null);
  // Refused: nothing happens to the file, and the film comes back.
  if (!(await begin(request))) player.show(film);
}

async function remove({ clip, session }: OpenClip) {
  await session.save();
  // A clip that is open is not deleted.
  await setOpenClip(null).catch(console.warn);
  openLibrary();
  await removeClips([clip.id]);
}

const STRENGTHS: { strength: ShrinkStrength; name: string; share: number; note: string }[] = [
  { strength: "light", name: "About a third smaller", share: 0.7, note: "The picture loses a little detail." },
  { strength: "strong", name: "About half the size", share: 0.5, note: "It loses more, most of all in busy scenes." },
];

function Smaller({ onClose }: { onClose: () => void }) {
  const open = useOpen();
  const { clip } = open;
  const start = (strength: ShrinkStrength) => {
    onClose();
    void onTheRecording(open, { kind: "shrink", clip_ids: [clip.id], strength });
  };
  return (
    <Dialog title="Make the recording smaller" className="ed-smaller" onClose={onClose}>
      <div>
        <p className="soft">
          All of the recording is encoded again and takes the place of the old file, now {formatBytes(clip.file_size_bytes)}.
          Length, size of the picture, HDR and all sound tracks stay as they are; what you changed here is not applied. This
          cannot be undone.
        </p>
        {STRENGTHS.map(({ strength, name, share, note }) => (
          <button key={strength} type="button" className="btn" onClick={() => start(strength)}>
            <span>
              {name}
              <small className="soft">{note}</small>
            </span>
            <span className="num soft">about {formatBytes(clip.file_size_bytes * share)}</span>
          </button>
        ))}
        <p className="small soft">If it would hardly get smaller, it stays as it is.</p>
        <div className="row end">
          <button type="button" className="btn" data-autofocus onClick={onClose}>
            Cancel
          </button>
        </div>
      </div>
    </Dialog>
  );
}
