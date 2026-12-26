// Parts of the bar at the top for the one clip or screenshot that is open: back, its name,
// and the others of its evening.
import { useEffect, useMemo, useRef, useState, type ReactNode } from "react";
import { openLibrary } from "../state/view";
import type { ClipRecord } from "../types";
import { ownName, playedAt, type Played } from "../utils/clips";
import { eveningName, eveningOf, whenPlayed } from "../utils/evenings";
import { Icon } from "./icons";
import { useKeys } from "./keys";

export function BackButton() {
  return (
    <button type="button" className="btn" title="Back to the Library (Esc)" onClick={openLibrary}>
      <Icon name="back" />
      Library
    </button>
  );
}

interface NameProps {
  one: Played & Pick<ClipRecord, "title" | "game_name">;
  /** "clip" */
  what: string;
  rename: (name: string) => void;
  /** Stands between the name and when it was. */
  children?: ReactNode;
}

/** The name; a click or F2 changes it. */
export function Name({ one, what, rename, children }: NameProps) {
  const [editing, setEditing] = useState(false);
  const heading = useRef<HTMLHeadingElement>(null);
  const own = ownName(one);
  const when = whenPlayed(one, new Date());

  // What a screen reader says first, and where Tab starts.
  useEffect(() => heading.current?.focus({ preventScroll: true }), []);
  useKeys((key) => {
    if (key !== "F2") return false;
    setEditing(true);
    return true;
  });

  const done = (name: string | null) => {
    setEditing(false);
    if (name !== null) rename(name);
    window.requestAnimationFrame(() => heading.current?.focus({ preventScroll: true }));
  };
  return (
    <div className="ed-name">
      {editing ? (
        <NameField name={own ?? ""} usual={one.game_name} what={what} done={done} />
      ) : (
        <h1 ref={heading} tabIndex={-1}>
          <button type="button" className="cut" title={`${one.title}\nChange the name (F2)`} onClick={() => setEditing(true)}>
            {own ?? one.game_name}
          </button>
        </h1>
      )}
      {children}
      <span className="soft cut">{own ? `${one.game_name}, ${when}` : when}</span>
    </div>
  );
}

interface NameFieldProps {
  name: string;
  usual: string;
  what: string;
  done: (name: string | null) => void;
}

function NameField({ name, usual, what, done }: NameFieldProps) {
  const [text, setText] = useState(name);
  const over = useRef(false);
  const end = (value: string | null) => {
    // Enter takes the field away, which is one more "blur".
    if (over.current) return;
    over.current = true;
    done(value);
  };
  useKeys(
    (key) => {
      if (key !== "Escape" && key !== "Enter") return false;
      end(key === "Enter" ? text : null);
      return true;
    },
    { whileTyping: true }
  );
  return (
    <input
      type="text"
      className="ed-namefield"
      aria-label={`Name of the ${what}`}
      placeholder={usual}
      maxLength={200}
      value={text}
      autoFocus
      onFocus={(e) => e.currentTarget.select()}
      onChange={(e) => setText(e.target.value)}
      onBlur={() => end(text)}
    />
  );
}

/** Those of the evening of `one` in the order of the Library, and which of them it is. */
export function useEvening<T extends Played & { id: string }>(one: T, all: readonly T[]) {
  const evening = eveningOf(playedAt(one));
  const together = useMemo(() => all.filter((c) => eveningOf(playedAt(c)) === evening), [all, evening]);
  return { evening, together, at: together.findIndex((c) => c.id === one.id) };
}

interface PagerProps {
  others: { evening: string; together: readonly { id: string }[]; at: number };
  /** "clip" */
  what: string;
  open: (id: string) => void;
}

/** "3 of 7 tonight", and the way to the ones before and after. */
export function Pager({ others: { evening, together, at }, what, open }: PagerProps) {
  const go = (by: number) => {
    const next = together[at + by];
    if (next) open(next.id);
  };
  useKeys((key) => {
    if (key !== "PageUp" && key !== "PageDown") return false;
    go(key === "PageUp" ? -1 : 1);
    return true;
  });
  if (at < 0 || together.length < 2) return null;
  const name = eveningName(evening, new Date());
  const said = /^(Tonight|Today|Last night)$/.test(name) ? name.toLowerCase() : `on ${name}`;
  const [before, next] = [`${what[0].toUpperCase()}${what.slice(1)} before`, `Next ${what}`];
  return (
    <nav className="ed-pager" aria-label={`${what[0].toUpperCase()}${what.slice(1)}s of this evening`}>
      <button type="button" className="btn plain square" aria-label={before} title={`${before} (Page Up)`} disabled={at === 0} onClick={() => go(-1)}>
        <Icon name="back" />
      </button>
      <span className="soft">
        {at + 1} of {together.length}
        <span className="ed-wide"> {said}</span>
      </span>
      <button type="button" className="btn plain square" aria-label={next} title={`${next} (Page Down)`} disabled={at === together.length - 1} onClick={() => go(1)}>
        <Icon name="forward" />
      </button>
    </nav>
  );
}
