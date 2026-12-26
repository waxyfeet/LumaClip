// One screenshot: look at it closely, cut away what nobody needs to see, send it. The file
// stays as it was taken; the part that is kept is remembered with it.
import { useEffect, useRef, useState } from "react";
import { openHdrOriginal, showScreenshotInFolder } from "../api";
import { BackButton, Name, Pager, useEvening } from "../kit/HeadParts";
import { Icon } from "../kit/icons";
import { useFreeKeyboard, useKeys } from "../kit/keys";
import { Menu } from "../kit/Popover";
import { JobsButton, LampButton, SaveButton } from "../kit/TopBar";
import { KeysDialog, type KeyLine } from "../library/KeysDialog";
import { memory } from "../library/place";
import { readScreenshots, useLibrary } from "../state/library";
import {
  comesBack,
  copyShot,
  cropHistories,
  cropShot,
  going,
  historyFor,
  redoStep,
  removeShot,
  renameShot,
  undoStep,
} from "../state/shots";
import { useStore } from "../state/store";
import { toastError, undoNewest } from "../state/toasts";
import { openLibrary, openShot } from "../state/view";
import type { PictureCrop, Screenshot } from "../types";
import { cropOf, frameOf, sameCrop } from "../utils/crop";
import { formatBytes } from "../utils/format";
import { Stage, type FullSize } from "./Stage";
import "./shot.css";

export function Shot({ id }: { id: string }) {
  const shot = useLibrary((l) => l.screenshots.find((s) => s.id === id));
  useEffect(() => void (memory.shot = id), [id]);
  return shot ? <Opened shot={shot} /> : <Missing />;
}

/** It may have been taken only now, and the list does not have it yet. */
function Missing() {
  const [asked, setAsked] = useState(false);
  useEffect(() => void readScreenshots().then(() => setAsked(true)), []);
  useKeys((key) => (key === "Escape" ? (openLibrary(), true) : key === "Ctrl+Z" && undoNewest()));
  return (
    <div className="app">
      <header className="top" />
      {asked && (
        <div className="ed-failed" role="alert">
          <h2>This screenshot cannot be found</h2>
          <p>It was deleted, or its drive is away.</p>
          <button type="button" className="btn main" onClick={openLibrary}>
            Back to the Library
          </button>
        </div>
      )}
    </div>
  );
}

const KEYS: KeyLine[] = [
  [["←", "→"], "Screenshot before, next one"],
  [["Space"], "Full size, and back"],
  [["C"], "Crop; then the arrows move the frame"],
  [["Shift"], "With the arrows: size the frame"],
  [["Ctrl Z", "Ctrl Y"], "Undo, redo"],
  [["Ctrl C"], "Copy for Discord"],
  [["F2"], "Change the name"],
  [["Del"], "Delete"],
  [["Esc"], "Back out"],
];

function Opened({ shot }: { shot: Screenshot }) {
  const others = useEvening(shot, useLibrary((l) => l.screenshots));
  const { together, at } = others;
  /** How it was cropped when that was begun; null: it is not being cropped. */
  const [begun, setBegun] = useState<{ crop: PictureCrop | null } | null>(null);
  /** The frame while the mouse moves it. */
  const [moving, setMoving] = useState<PictureCrop | null>(null);
  const [full, setFull] = useState<FullSize | null>(null);
  const [help, setHelp] = useState(false);
  const body = useRef<HTMLElement>(null);
  const freeKeyboard = useFreeKeyboard();
  const copy = useCopy(shot);
  const pressed = useRef(false);

  const startCrop = () => {
    setFull(null);
    setBegun({ crop: shot.crop });
  };
  const endCrop = (keep: boolean) => {
    if (!keep && begun) cropShot(shot, begun.crop);
    setBegun(null);
    // Not to a button, which Space would press: it shows the full size now.
    body.current?.focus({ preventScroll: true });
  };
  const remove = () => void removeShot(shot, together[at + 1] ?? together[at - 1]);
  const go = (by: number) => together[at + by] && openShot(together[at + by].id);

  useKeys((key, e) => {
    pressed.current ||= !e.repeat;
    if (key === "Ctrl+Z") {
      // Held down since it brought this screenshot back, it does not go on with its crops.
      if (pressed.current) undoStep(shot);
      return true;
    }
    if (key === "Ctrl+Y" || key === "Ctrl+Shift+Z") return redoStep(shot), true;
    // At its full size the arrows move the picture.
    if (key === "ArrowLeft" || key === "ArrowRight") return !full && (go(key === "ArrowLeft" ? -1 : 1), true);
    // Held down, a key would go on with the next screenshot.
    if (e.repeat) return ["Escape", "Delete", "C", "Ctrl+C"].includes(key);
    switch (key) {
      case "Escape":
        if (full) setFull(null);
        else openLibrary();
        return true;
      case "C":
        if (begun) endCrop(true);
        else startCrop();
        return true;
      case "Ctrl+C":
        // Text that somebody marked is copied as text.
        if (window.getSelection()?.toString()) return false;
        void copy.run();
        return true;
      case "Delete":
        remove();
        return true;
      case "?":
        setHelp(true);
        return true;
    }
    return false;
  });

  return (
    <div className="app" onFocus={freeKeyboard}>
      <header className="top ed-top">
        <BackButton />
        <Name one={shot} what="screenshot" rename={(name) => void renameShot(shot, name)} />
        <div className="grow" />
        <Pager others={others} what="screenshot" open={openShot} />
        <JobsButton />
        <LampButton />
        <SaveButton />
      </header>
      <main ref={body} className="shot-body" tabIndex={-1}>
        <Stage
          shot={shot}
          full={full}
          setFull={setFull}
          cropping={begun !== null}
          moving={moving}
          setMoving={setMoving}
          endCrop={endCrop}
        />
        <div className="shot-tools" role="group" aria-label="Cropping and sending">
          <button
            type="button"
            className={begun ? "btn" : "btn plain"}
            title={begun ? "Keep this part (Enter)" : "Crop (C)"}
            onClick={begun ? () => endCrop(true) : startCrop}
          >
            <Icon name={begun ? "ok" : "crop"} />
            {begun ? "Done" : "Crop"}
          </button>
          <UndoRedo shot={shot} />
          {begun && (
            <button type="button" className="btn plain" disabled={shot.crop === null} onClick={() => cropShot(shot, null)}>
              Whole picture
            </button>
          )}
          <span className="soft num cut">{figures(shot, moving)}</span>
          <span className="grow" />
          <button type="button" className="btn plain square" aria-label="Delete" title="Delete (Del)" onClick={remove}>
            <Icon name="bin" />
          </button>
          <More shot={shot} />
          <button
            type="button"
            className={`btn main job ${copy.phase}`}
            aria-busy={copy.phase === "working"}
            onClick={() => void copy.run()}
          >
            <Icon name={copy.phase === "done" ? "ok" : "copy"} />
            {copy.phase === "working" ? "Copying" : copy.phase === "done" ? "Copied. Press Ctrl+V in Discord" : "Copy for Discord"}
            {copy.phase === "idle" && <kbd>Ctrl C</kbd>}
          </button>
          <span className="unseen" role="status">
            {copy.phase === "done" && "Copied. Press Ctrl+V in Discord"}
          </span>
        </div>
      </main>
      {help && <KeysDialog lines={KEYS} onClose={() => setHelp(false)} />}
    </div>
  );
}

const sizeOf = ({ width, height }: Pick<Screenshot, "width" | "height">) => `${width} x ${height}`;

/** "2560 x 1440, HDR, 6.1 MB"; "1240 x 698 of 2560 x 1440" for a part of it. */
function figures(shot: Screenshot, moving: PictureCrop | null): string {
  const crop = cropOf(moving ?? frameOf(shot), shot);
  if (crop) return `${sizeOf(crop)} of ${sizeOf(shot)}`;
  return [sizeOf(shot), shot.is_hdr && "HDR", formatBytes(shot.picture_bytes)].filter(Boolean).join(", ");
}

/** As long as for a clip. */
const COPIED_MS = 4500;

/** Copies the part that is kept; `phase` as for the job of a clip. */
function useCopy(shot: Screenshot) {
  const [last, setLast] = useState<{ crop: PictureCrop | null; done: boolean } | null>(null);
  // After a crop it is about another part, which has not been copied.
  const phase = !last || !sameCrop(last.crop, shot.crop) ? "idle" : last.done ? "done" : "working";
  useEffect(() => {
    if (!last?.done) return;
    const timer = window.setTimeout(() => setLast(null), COPIED_MS);
    return () => window.clearTimeout(timer);
  }, [last]);
  const run = async () => {
    if (phase === "working") return;
    const mine = { crop: shot.crop, done: false };
    setLast(mine);
    const copied = await copyShot(shot);
    setLast((now) => (now !== mine ? now : copied ? { ...mine, done: true } : null));
  };
  return { phase, run };
}

function UndoRedo({ shot }: { shot: Screenshot }) {
  const histories = useStore(cropHistories);
  const { past, future } = historyFor(shot, histories);
  const gone = comesBack(shot, useStore(going), histories) !== null;
  return (
    <>
      <button
        type="button"
        className="btn plain square"
        aria-label="Undo"
        title={gone ? "Bring back the deleted screenshot (Ctrl+Z)" : "Undo (Ctrl+Z)"}
        disabled={!gone && past.length === 0}
        onClick={() => undoStep(shot)}
      >
        <Icon name="undo" />
      </button>
      <button
        type="button"
        className="btn plain square"
        aria-label="Redo"
        title="Redo (Ctrl+Y)"
        disabled={future.length === 0}
        onClick={() => redoStep(shot)}
      >
        <Icon name="redo" />
      </button>
    </>
  );
}

function More({ shot }: { shot: Screenshot }) {
  const button = useRef<HTMLButtonElement>(null);
  const [shown, setShown] = useState(false);
  return (
    <>
      <button ref={button} type="button" className="btn plain" aria-haspopup="menu" aria-expanded={shown} onClick={() => setShown(!shown)}>
        More
        <Icon name="down" size={14} />
      </button>
      {shown && (
        <Menu
          anchor={button}
          align="right"
          label="More"
          onClose={() => setShown(false)}
          items={[
            {
              label: "Show in folder",
              icon: "folder",
              run: () => void showScreenshotInFolder(shot.id).catch((e) => toastError("Not shown", e)),
            },
            {
              label: "Open the HDR original",
              icon: "external",
              note: shot.has_original
                ? "As the game drew it, for an HDR screen"
                : shot.is_hdr
                  ? "It was not kept, or is not there any more"
                  : "This one was not taken in HDR",
              disabled: !shot.has_original,
              run: () => void openHdrOriginal(shot.id).catch((e) => toastError("Not opened", e)),
            },
          ]}
        />
      )}
    </>
  );
}
