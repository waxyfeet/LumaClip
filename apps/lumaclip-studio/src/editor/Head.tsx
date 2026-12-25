// The bar at the top: back, what this clip is, and the others of its evening.
import { useEffect, useMemo, useRef, useState } from "react";
import { Icon } from "../kit/icons";
import { useKeys } from "../kit/keys";
import { JobsButton, LampButton, SaveButton } from "../kit/TopBar";
import { rename, star, useLibrary } from "../state/library";
import { openClip, openLibrary } from "../state/view";
import { ownName, playedAt } from "../utils/clips";
import { eveningName, eveningOf, whenPlayed } from "../utils/evenings";
import { clipNow, useClip, useOpen } from "./open";

export function Head() {
  const { session } = useOpen();
  useKeys((key, e) => {
    if (key !== "Escape") return false;
    if (e.repeat) return true;
    // First what is half done, then the screen.
    if (session.marked.get()) session.marked.set(null);
    else openLibrary();
    return true;
  });
  return (
    <header className="top ed-top">
      <button type="button" className="btn" title="Back to the Library (Esc)" onClick={openLibrary}>
        <Icon name="back" />
        Library
      </button>
      <Name />
      <div className="grow" />
      <Pager />
      <JobsButton />
      <LampButton />
      <SaveButton />
    </header>
  );
}

/** The name; a click or F2 changes it. */
function Name() {
  const clip = useClip();
  const [editing, setEditing] = useState(false);
  const heading = useRef<HTMLHeadingElement>(null);
  const own = ownName(clip);
  const when = whenPlayed(clip, new Date());

  // What a screen reader says first, and where Tab starts.
  useEffect(() => heading.current?.focus({ preventScroll: true }), []);
  useKeys((key, e) => {
    if (key !== "F2" && key !== "S") return false;
    // Held down it is still one press.
    if (e.repeat) return true;
    if (key === "F2") setEditing(true);
    else void star([clip.id], !clip.starred);
    return true;
  });

  const done = (name: string | null) => {
    setEditing(false);
    if (name !== null) void rename(clipNow(clip), name);
    window.requestAnimationFrame(() => heading.current?.focus({ preventScroll: true }));
  };
  return (
    <div className="ed-name">
      {editing ? (
        <NameField name={own ?? ""} usual={clip.game_name} done={done} />
      ) : (
        <h1 ref={heading} tabIndex={-1}>
          <button type="button" className="cut" title={`${clip.title}\nChange the name (F2)`} onClick={() => setEditing(true)}>
            {own ?? clip.game_name}
          </button>
        </h1>
      )}
      <button
        type="button"
        className={clip.starred ? "ed-star on" : "ed-star"}
        aria-pressed={clip.starred}
        aria-label="Star"
        title={clip.starred ? "Starred: it is never tidied away (S)" : "Star it, so that it is never tidied away (S)"}
        onClick={() => void star([clip.id], !clip.starred)}
      >
        <Icon name="star" size={16} solid={clip.starred} />
      </button>
      <span className="soft cut">{own ? `${clip.game_name}, ${when}` : when}</span>
    </div>
  );
}

function NameField({ name, usual, done }: { name: string; usual: string; done: (name: string | null) => void }) {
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
      aria-label="Name of the clip"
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

/** "3 of 7 tonight": the clips of that evening, in the order of the Library. */
function Pager() {
  const { clip } = useOpen();
  const clips = useLibrary((l) => l.clips);
  const evening = eveningOf(playedAt(clip));
  const together = useMemo(
    () => clips.filter((c) => eveningOf(playedAt(c)) === evening),
    [clips, evening]
  );
  const at = together.findIndex((c) => c.id === clip.id);
  const go = (by: number) => {
    const next = together[at + by];
    if (next) openClip(next.id);
  };
  useKeys((key) => {
    if (key !== "PageUp" && key !== "PageDown") return false;
    go(key === "PageUp" ? -1 : 1);
    return true;
  });
  if (at < 0 || together.length < 2) return null;
  const name = eveningName(evening, new Date());
  const said = /^(Tonight|Today|Last night)$/.test(name) ? name.toLowerCase() : `on ${name}`;
  return (
    <nav className="ed-pager" aria-label="Clips of this evening">
      <button type="button" className="btn plain square" aria-label="Clip before" title="Clip before (Page Up)" disabled={at === 0} onClick={() => go(-1)}>
        <Icon name="back" />
      </button>
      <span className="soft">
        {at + 1} of {together.length}
        <span className="ed-wide"> {said}</span>
      </span>
      <button type="button" className="btn plain square" aria-label="Next clip" title="Next clip (Page Down)" disabled={at === together.length - 1} onClick={() => go(1)}>
        <Icon name="forward" />
      </button>
    </nav>
  );
}
