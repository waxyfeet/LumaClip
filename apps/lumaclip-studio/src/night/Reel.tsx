// All clips of the evening in a row, and what was decided about each.
import { memo, useEffect, useRef } from "react";
import { Icon } from "../kit/icons";
import { pictureOf, useLibrary } from "../state/library";
import type { ClipRecord } from "../types";
import { ownName } from "../utils/clips";
import type { Mark } from "./round";

const MARKS = {
  star: { icon: "star", text: "starred" },
  keep: { icon: "ok", text: "kept" },
  bin: { icon: "bin", text: "to be deleted" },
} as const;

interface ReelProps {
  clips: readonly ClipRecord[];
  /** Null: none, at the end. */
  current: string | null;
  markOf: (clip: ClipRecord) => Mark | null;
  onGo: (clip: ClipRecord) => void;
}

export function Reel({ clips, current, markOf, onGo }: ReelProps) {
  const row = useRef<HTMLElement>(null);
  useEffect(() => {
    const on = row.current?.querySelector("[aria-current]");
    on?.scrollIntoView({ block: "nearest", inline: "nearest" });
  }, [current]);
  return (
    <nav
      ref={row}
      className="night-reel"
      aria-label="The clips of the evening"
      onWheel={(e) => {
        if (Math.abs(e.deltaY) > Math.abs(e.deltaX)) e.currentTarget.scrollLeft += e.deltaY;
      }}
    >
      <ol>
        {clips.map((clip) => (
          <li key={clip.id}>
            <ReelClip clip={clip} mark={markOf(clip)} current={clip.id === current} onGo={onGo} />
          </li>
        ))}
      </ol>
    </nav>
  );
}

interface ReelClipProps {
  clip: ClipRecord;
  mark: Mark | null;
  current: boolean;
  onGo: (clip: ClipRecord) => void;
}

const ReelClip = memo(function ReelClip({ clip, mark, current, onGo }: ReelClipProps) {
  useLibrary((l) => l.pictures[clip.id]);
  const picture = pictureOf(clip);
  const name = ownName(clip) ?? clip.game_name;
  return (
    <button
      type="button"
      className={mark === "bin" ? "binned" : undefined}
      aria-current={current ? "true" : undefined}
      title={name}
      onClick={() => onGo(clip)}
    >
      <span className="night-thumb">
        {picture && <img src={picture} alt="" draggable={false} />}
        {mark && (
          <span className="night-mark">
            <Icon name={MARKS[mark].icon} size={14} solid={mark === "star"} />
          </span>
        )}
      </span>
      <span className="night-label cut">{name}</span>
      {mark && <span className="unseen">, {MARKS[mark].text}</span>}
    </button>
  );
});
