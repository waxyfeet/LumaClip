import { memo, useRef, useState } from "react";
import { Icon } from "../kit/icons";
import { LightStrip } from "../kit/LightStrip";
import { rename, useLibrary } from "../state/library";
import type { ClipRecord } from "../types";
import { ownName, playedAt } from "../utils/clips";
import { editOf, keptMs } from "../utils/edit";
import { timeOfDay, whenPlayed } from "../utils/evenings";
import { clock } from "../utils/format";
import { awayText, unreachablePlaceOf } from "../utils/offline";
import { open, pickedClips } from "./actions";
import { CardButtons } from "./CardButtons";
import { dragOut, wasDragged } from "./dragOut";
import { recordingText } from "./MoreMenu";
import { NameField } from "./NameField";
import { Picture } from "./Picture";
import { closePile, goTo, move, openPile, pickUpTo, place, togglePicked, usePlace } from "./place";
import { mouseRests, stopPreview } from "./preview";
import { headKey } from "./shelf";
import { useCopy } from "./useCopy";

interface CardProps {
  clip: ClipRecord;
  /** The other saves of its moment, when they lie under it. */
  below: readonly ClipRecord[];
  /** The place an open pile was opened from, or a clip of it. */
  part?: "head" | "inside";
  /** Deletes the other clips of the open pile. */
  onKeep?: () => void;
}

const UNNAMED = "No name yet";

/** A clip: its moment as a picture, its name, when it was. All it can do is on it. */
export const Card = memo(function Card({ clip, below, part, onKeep }: CardProps) {
  const key = part === "head" ? headKey(clip.id) : clip.id;
  const saves = below.length + 1;
  const isPile = below.length > 0;
  const isHead = part === "head";

  const isCurrent = usePlace((p) => p.current === key);
  const picked = usePlace((p) => !isHead && (p.picked.has(clip.id) || below.some((c) => p.picked.has(c.id))));
  const menu = usePlace((p) => (p.menu?.key === key ? p.menu : null));
  const naming = usePlace((p) => p.naming === key);
  const away = useLibrary((l) => unreachablePlaceOf(l.offline.clips, clip.id));
  const isNew = useLibrary((l) => l.fresh.has(clip.id)) && !clip.starred && clip.reviewed_at === null;
  const [mouse, setMouse] = useState(false);
  const [keyboard, setKeyboard] = useState(false);
  const film = useRef<HTMLSpanElement>(null);
  const copy = useCopy([clip]);

  const name = ownName(clip);
  const at = playedAt(clip);
  const edit = editOf(clip);
  const length = edit ? `${clock(keptMs(edit))} of ${clock(clip.duration_ms)}` : clock(clip.duration_ms);
  const pileText = isPile ? `${saves} saves of this moment` : null;
  const under = away ? awayText(away) : isHead ? "Close" : [name && clip.game_name, pileText].filter(Boolean).join(", ") || UNNAMED;
  const label = [name ?? clip.game_name, name && clip.game_name, whenPlayed(clip, new Date()), length, isNew && "new", pileText, away && awayText(away)]
    .filter(Boolean)
    .join(", ");

  const click = (e: React.MouseEvent) => {
    if (wasDragged()) return;
    if (isHead) closePile();
    else if (e.shiftKey) pickUpTo(key);
    else if (e.ctrlKey || e.metaKey || place.get().picked.size > 0) togglePicked(key);
    else if (isPile) openPile({ key, save: null, clip, below });
    else open(clip);
  };
  const toDrag = () => {
    const { picked: all } = place.get();
    return all.has(clip.id) ? pickedClips().map((c) => c.id) : [clip.id];
  };

  return (
    <li
      className={["lib-card", picked && "is-picked", away && "is-away", isPile && "is-pile", isHead && "is-head"].filter(Boolean).join(" ")}
      data-card={key}
      onFocus={() => {
        setKeyboard(true);
        if (place.get().current !== key) move({ current: key });
      }}
      onBlur={(e) => {
        if (!e.currentTarget.contains(e.relatedTarget)) setKeyboard(false);
      }}
      onContextMenu={(e) => {
        e.preventDefault();
        if (!isHead) move({ current: key, menu: { key, what: "more", at: { x: e.clientX, y: e.clientY } } });
      }}
    >
      <div
        className="lib-frame"
        onPointerEnter={() => {
          setMouse(true);
          if (film.current && !away && !isHead) mouseRests(clip, film.current);
        }}
        onPointerLeave={() => {
          setMouse(false);
          stopPreview();
        }}
      >
        <div
          className="lib-open"
          data-open
          role="link"
          tabIndex={isCurrent ? 0 : -1}
          aria-label={label}
          aria-expanded={isPile || isHead ? isHead : undefined}
          title={`${name ?? clip.game_name}\n${recordingText(clip)}\n${clip.file_path}`}
          onClick={click}
          draggable={!away && !isHead}
          onDragStart={(e) => dragOut(e, toDrag())}
        >
          <Picture clip={clip} />
          <span className="lib-stage" ref={film} />
          {clip.starred && <Icon name="star" solid />}
          <span className="lib-length num">{isHead ? pileText : length}</span>
        </div>
        {!isHead && (
          <CardButtons
            clip={clip}
            below={below}
            card={key}
            copy={copy}
            away={away}
            menu={menu}
            picked={picked}
            shown={mouse || keyboard || menu !== null}
            tab={isCurrent ? 0 : -1}
          />
        )}
      </div>
      <div className="lib-strip">{!isHead && <LightStrip clip={clip} />}</div>
      <div className="lib-name">
        {naming ? (
          <NameField
            clip={clip}
            onDone={(text, byKey) => {
              move({ naming: null });
              if (byKey) goTo(key);
              if (text !== null) void rename(clip, text);
            }}
          />
        ) : (
          <button
            type="button"
            className={name ? "cut" : "cut soft"}
            tabIndex={isCurrent && !isHead ? 0 : -1}
            title={name ?? "Give it a name"}
            aria-label={`${name ?? clip.game_name}, rename`}
            disabled={isHead}
            onClick={() => move({ current: key, naming: key })}
          >
            {name ?? clip.game_name}
          </button>
        )}
        <time className="num" dateTime={at.toISOString()}>
          {timeOfDay(at)}
          {part === "inside" && `:${String(at.getSeconds()).padStart(2, "0")}`}
        </time>
      </div>
      <p className="lib-under cut" title={under}>
        {isNew && <b>New</b>}
        {isNew && ", "}
        {isNew && under === UNNAMED ? "no name yet" : under}
      </p>
      {onKeep && (
        <button type="button" className="btn lib-keep" onClick={onKeep}>
          Keep only this one
        </button>
      )}
    </li>
  );
});
