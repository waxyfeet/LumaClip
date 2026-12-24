// The rows of Storage for what is not in the Library and could be: recordings that were
// not saved, videos it does not know, and an earlier list of clips. They work at once and
// have nothing to do with Save.
import { useCallback, useEffect, useState } from "react";
import {
  addLostClips,
  findLostClips,
  getUnsavedRecordings,
  listCatalogueCopies,
  openUnsavedRecordingsFolder,
  restoreCatalogueCopy,
  retryUnsavedRecordings,
} from "../api";
import { refreshLibrary } from "../state/library";
import { ask } from "../state/question";
import { sentence, toast, toastError } from "../state/toasts";
import type { CatalogueCopy, LostClip, UnsavedRecordingsInfo, UnsavedRetryInfo } from "../types";
import { count } from "../utils/format";
import { roughSize } from "../utils/recording";
import { exeEntryFileName as fileName } from "../utils/settings";
import { Row } from "./Row";

const day = (ms: number) => new Date(ms).toLocaleDateString("en-GB", { day: "numeric", month: "long", year: "numeric" });

/** What a new try did: "1 of 2 is in the Library now. The other one: the disk is full." */
function outcome({ saved, failed, discarded, last_error }: UnsavedRetryInfo): string {
  return [
    saved > 0 && `${count(saved, "recording is", "recordings are")} in the Library now.`,
    discarded > 0 && `${count(discarded, "recording was", "recordings were")} empty and ${discarded === 1 ? "is" : "are"} gone.`,
    failed > 0 && `${count(failed, "recording", "recordings")} still could not be saved${last_error ? `: ${last_error}` : "."}`,
  ]
    .filter(Boolean)
    .join(" ") || "Nothing was waiting any more.";
}

export function WaitingRow() {
  const [waiting, setWaiting] = useState<UnsavedRecordingsInfo | null>(null);
  const [busy, setBusy] = useState(false);
  const [said, setSaid] = useState<string | null>(null);
  const read = useCallback(() => void getUnsavedRecordings().then(setWaiting).catch(console.error), []);
  useEffect(() => {
    read();
    // They can be deleted in the Explorer meanwhile.
    window.addEventListener("focus", read);
    return () => window.removeEventListener("focus", read);
  }, [read]);

  const again = async () => {
    setBusy(true);
    setSaid(null);
    try {
      const result = await retryUnsavedRecordings();
      setSaid(outcome(result));
      if (result.saved > 0) void refreshLibrary();
    } catch (e) {
      setSaid(sentence(e));
    } finally {
      setBusy(false);
      read();
    }
  };
  const some = (waiting?.count ?? 0) > 0;
  return (
    <Row
      id="waiting"
      when={some || said !== null}
      note={
        said ??
        (waiting && some
          ? `${count(waiting.count, "recording")} (${roughSize(waiting.total_bytes)}) could not be saved. LumaClip tries again after its next update, or now`
          : "None")
      }
    >
      {some && (
        <>
          <button
            type="button"
            className="set-value plain"
            title={waiting?.folders.join("\n")}
            onClick={() => void openUnsavedRecordingsFolder().catch((e) => toastError("The folder did not open", e))}
          >
            Show the folder
          </button>
          <button type="button" className="set-value" disabled={busy} onClick={() => void again()}>
            {busy ? "Trying" : "Try again now"}
          </button>
        </>
      )}
    </Row>
  );
}

export function LostRow() {
  const [found, setFound] = useState<LostClip[] | null>(null);
  const [left, setLeft] = useState<ReadonlySet<string>>(new Set());
  const [busy, setBusy] = useState(false);
  const [said, setSaid] = useState<string | null>(null);

  const look = async () => {
    setBusy(true);
    setSaid(null);
    setFound(null);
    try {
      const lost = await findLostClips();
      setLeft(new Set());
      setFound(lost.length > 0 ? lost : null);
      if (lost.length === 0) setSaid("None: the Library knows every video in the clips folder");
    } catch (e) {
      setSaid(sentence(e));
    } finally {
      setBusy(false);
    }
  };
  const chosen = (found ?? []).filter((f) => !left.has(f.path));
  const add = async () => {
    setBusy(true);
    try {
      const added = await addLostClips(chosen.map((f) => f.path));
      setSaid(`${count(added, "video is", "videos are")} in the Library now`);
      setFound(null);
      void refreshLibrary();
    } catch (e) {
      setSaid(sentence(e));
    } finally {
      setBusy(false);
    }
  };

  return (
    <Row
      id="lost"
      note={busy && !found ? "Looking through the clips folder" : (said ?? undefined)}
      below={
        found && (
          <div className="set-found">
            <ul>
              {found.map((f) => (
                <li key={f.path}>
                  <label>
                    <input
                      type="checkbox"
                      checked={!left.has(f.path)}
                      onChange={(e) => {
                        const next = new Set(left);
                        if (e.target.checked) next.delete(f.path);
                        else next.add(f.path);
                        setLeft(next);
                      }}
                    />
                    <span className="cut grow" title={f.path}>
                      {fileName(f.path)}
                    </span>
                    <small className="dim">
                      {day(f.modified_ms)}, {roughSize(f.file_size_bytes)}
                    </small>
                  </label>
                </li>
              ))}
            </ul>
            <button type="button" className="set-value" disabled={busy || chosen.length === 0} onClick={() => void add()}>
              {busy ? "Adding" : `Add ${count(chosen.length, "video")}`}
            </button>
          </div>
        )
      }
    >
      <button type="button" className="set-value" disabled={busy} onClick={() => void look()}>
        Look for lost clips
      </button>
    </Row>
  );
}

export function EarlierRow() {
  const [copies, setCopies] = useState<CatalogueCopy[] | null>(null);
  const [busy, setBusy] = useState(false);
  const [said, setSaid] = useState<string | null>(null);

  const show = async () => {
    setSaid(null);
    try {
      const all = await listCatalogueCopies();
      if (all.length > 0) setCopies(all);
      else setSaid("There is no copy yet. LumaClip makes one on every day it is used");
    } catch (e) {
      setSaid(sentence(e));
    }
  };
  const back = async (copy: CatalogueCopy) => {
    const sure = await ask({
      title: `Go back to the Library of ${day(copy.made_ms)}?`,
      text: `It has ${count(copy.clips, "clip")}, with their names, stars and edits of that day. No video is deleted or changed. What came later can be added again with "Look for lost clips", and the Library of today is kept as a copy too.`,
      yes: "Go back to it",
    });
    if (!sure) return;
    setBusy(true);
    try {
      const clips = await restoreCatalogueCopy(copy.name);
      setCopies(null);
      setSaid(null);
      toast(`The Library of ${day(copy.made_ms)} is back, with ${count(clips, "clip")}`);
      void refreshLibrary();
    } catch (e) {
      toastError("The Library is as it was", e);
    } finally {
      setBusy(false);
    }
  };

  return (
    <Row
      id="earlier"
      note={said ?? undefined}
      below={
        copies && (
          <ul className="set-copies">
            {copies.map((c) => (
              <li key={c.name}>
                <span className="grow">{day(c.made_ms)}</span>
                <small className="dim">{count(c.clips, "clip")}</small>
                <button type="button" className="set-value" disabled={busy} onClick={() => void back(c)}>
                  Go back to this
                </button>
              </li>
            ))}
          </ul>
        )
      }
    >
      <button type="button" className="set-value" aria-expanded={copies !== null} onClick={() => (copies ? setCopies(null) : void show())}>
        {copies ? "Close the list" : "Show the copies"}
      </button>
    </Row>
  );
}
