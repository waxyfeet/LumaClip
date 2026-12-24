import { useMemo, useRef, useState } from "react";
import { jobStage } from "../kit/controls";
import { Icon } from "../kit/icons";
import { Menu } from "../kit/Popover";
import { useLibrary } from "../state/library";
import type { ClipRecord } from "../types";
import { clock, count } from "../utils/format";
import { pilesOf } from "../utils/piles";
import { remove, toggleStar } from "./actions";
import { CopyMenu } from "./CopyMenu";
import { pickedItems } from "./MoreMenu";
import { move, pickNone, usePlace } from "./place";
import { useCopy } from "./useCopy";
import { sizeText } from "./words";

/** The key of the menu of the selection, next to those of the cards. */
export const BAR = "bar";

/** What can be done with the clips that are selected. */
export function Bar() {
  const picked = usePlace((p) => p.picked);
  const all = useLibrary((l) => l.clips);
  const clips = useMemo(() => all.filter((c) => picked.has(c.id)), [all, picked]);
  if (clips.length === 0) return null;
  return <Selected clips={clips} />;
}

function Selected({ clips }: { clips: ClipRecord[] }) {
  const copyButton = useRef<HTMLButtonElement>(null);
  const moreButton = useRef<HTMLButtonElement>(null);
  const menu = usePlace((p) => p.menu?.key === BAR);
  const [more, setMore] = useState(false);
  const copy = useCopy();
  const { phase, job } = copy;
  // Of several saves of one moment only the best is sent: the first of its pile.
  const toSend = useMemo(() => pilesOf(clips).map((pile) => pile[0]), [clips]);
  const same = clips.length - toSend.length;
  const long = clips.reduce((sum, c) => sum + c.duration_ms, 0);
  const bytes = clips.reduce((sum, c) => sum + c.file_size_bytes, 0);
  const starred = clips.every((c) => c.starred);
  return (
    <div className="lib-bar" role="region" aria-label="Selected clips">
      <p role="status">
        <b>{count(clips.length, "clip")}</b>
        <span className="num soft">
          {clock(long)}, {sizeText(bytes)}
        </span>
      </p>
      <span className="grow" />
      <button
        ref={copyButton}
        type="button"
        className={`btn main job ${phase}`}
        style={{ "--fill": `${(phase === "working" ? (job?.progress ?? 0) : 0) * 100}%` } as React.CSSProperties}
        aria-haspopup="menu"
        aria-expanded={menu}
        aria-busy={phase === "working"}
        title={phase === "failed" ? (job?.error ?? undefined) : undefined}
        onClick={() => {
          if (phase === "failed") copy.again();
          else if (phase !== "working") move({ menu: menu ? null : { key: BAR, what: "copy" } });
        }}
      >
        <Icon name={phase === "done" ? "ok" : phase === "failed" ? "warning" : "copy"} />
        {phase === "working"
          ? jobStage(job)
          : phase === "done"
            ? "Copied. Press Ctrl+V in Discord"
            : phase === "failed"
              ? "Did not work. Try again"
              : "Copy for Discord"}
      </button>
      <button type="button" className="btn" aria-pressed={starred} onClick={() => toggleStar(clips)}>
        <Icon name="star" solid={starred} />
        Star
      </button>
      <button type="button" className="btn" onClick={() => void remove(clips)}>
        <Icon name="bin" />
        Delete
      </button>
      <button
        ref={moreButton}
        type="button"
        className="btn"
        aria-haspopup="menu"
        aria-expanded={more}
        onClick={() => setMore(!more)}
      >
        More
      </button>
      <button type="button" className="btn plain square" aria-label="Select nothing" title="Select nothing (Esc)" onClick={pickNone}>
        <Icon name="close" />
      </button>
      {menu && (
        <CopyMenu
          clips={toSend}
          skipped={same}
          anchor={copyButton}
          align="right"
          onClose={() => move({ menu: null })}
          onChoose={copy.start}
        />
      )}
      {more && (
        <Menu
          anchor={moreButton}
          align="right"
          label="More for the selected clips"
          onClose={() => setMore(false)}
          items={pickedItems(clips)}
        />
      )}
    </div>
  );
}
