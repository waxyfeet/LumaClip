import { useMemo, useRef, useState, type RefObject } from "react";
import { jobIcon, jobReason, jobText } from "../kit/controls";
import { Icon } from "../kit/icons";
import { Menu } from "../kit/Popover";
import { useLibrary } from "../state/library";
import type { ClipRecord } from "../types";
import { clock, count } from "../utils/format";
import { askWhatToCopy, idsOf, remove, toggleStar, toSend } from "./actions";
import { CopyMenu } from "./CopyMenu";
import { pickedItems } from "./MoreMenu";
import { BAR, move, pickNone, usePlace } from "./place";
import { useCopy } from "./useCopy";
import { sizeText } from "./words";

export { BAR };

/** What can be done with the clips that are selected. */
export function Bar() {
  const picked = usePlace((p) => p.picked);
  const all = useLibrary((l) => l.clips);
  const clips = useMemo(() => all.filter((c) => picked.has(c.id)), [all, picked]);
  if (clips.length === 0) return null;
  return <Selected clips={clips} />;
}

function Selected({ clips }: { clips: ClipRecord[] }) {
  const moreButton = useRef<HTMLButtonElement>(null);
  const [more, setMore] = useState(false);
  const best = useMemo(() => toSend(clips), [clips]);
  const long = clips.reduce((sum, c) => sum + c.duration_ms, 0);
  const bytes = clips.reduce((sum, c) => sum + c.file_size_bytes, 0);
  const starred = clips.every((c) => c.starred);
  const multi = clips.length >= 2;
  return (
    <div className="lib-bar" role="region" aria-label="Selected clips">
      <p role="status">
        <b>{count(clips.length, "clip")}</b>
        <span className="num soft">
          {clock(long)}, {sizeText(bytes)}
        </span>
      </p>
      <span className="grow" />
      <CopySelected
        key={idsOf(best).join()}
        clips={best}
        skipped={clips.length - best.length}
        primary={!multi}
        fallbackAnchor={moreButton}
      />
      {multi && (
        <button
          type="button"
          className="btn main"
          onClick={() => move({ stitchIds: idsOf(clips) })}
        >
          <Icon name="stitch" />
          Stitch together
        </button>
      )}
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

/** Copies these clips. On multi-select it only shows once a copy is active, keeping CopyMenu mounted for Ctrl+C. */
function CopySelected({
  clips,
  skipped,
  primary,
  fallbackAnchor,
}: {
  clips: ClipRecord[];
  skipped: number;
  primary: boolean;
  fallbackAnchor: RefObject<HTMLElement | null>;
}) {
  const button = useRef<HTMLButtonElement>(null);
  const menu = usePlace((p) => p.menu?.key === BAR);
  const copy = useCopy(clips);
  const { phase, job } = copy;
  const close = () => move({ menu: null });
  const showButton = primary || phase !== "idle";
  return (
    <>
      {showButton && (
        <button
          ref={button}
          type="button"
          className={`btn ${primary ? "main " : ""}job ${phase}`}
          style={{ "--fill": `${(phase === "working" ? (job?.progress ?? 0) : 0) * 100}%` } as React.CSSProperties}
          aria-haspopup="menu"
          aria-expanded={menu}
          aria-busy={phase === "working"}
          title={jobReason(copy)}
          onClick={() => {
            if (phase === "failed" || phase === "ready") copy.again();
            else if (menu) close();
            else if (phase !== "working") askWhatToCopy(clips, { key: BAR });
          }}
        >
          <Icon name={jobIcon(copy, "copy")} />
          {jobText(copy, "Copied. Press Ctrl+V in Discord") ?? "Copy for Discord"}
        </button>
      )}
      {menu && (
        <CopyMenu
          clips={clips}
          skipped={skipped}
          anchor={showButton ? button : fallbackAnchor}
          align="right"
          onClose={close}
          onChoose={copy.start}
        />
      )}
    </>
  );
}
