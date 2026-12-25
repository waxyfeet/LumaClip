// The column beside the film: the clip's name, what it is, and what becomes of it.
import { useEffect, useRef, type RefObject } from "react";
import { Icon, type IconName } from "../kit/icons";
import { LightStrip } from "../kit/LightStrip";
import type { ClipRecord } from "../types";
import { ownName, playedAt } from "../utils/clips";
import { timeOfDay } from "../utils/evenings";
import { clock } from "../utils/format";
import { soFar, type Mark, type Tally } from "./round";

const ACTS: { mark: Mark; key: string; icon: IconName; label: string; note: string }[] = [
  { mark: "star", key: "ArrowUp", icon: "arrowUp", label: "Star it", note: "never cleaned up" },
  { mark: "keep", key: "Enter", icon: "enter", label: "Keep", note: "next clip" },
  { mark: "bin", key: "ArrowDown", icon: "arrowDown", label: "Delete", note: "at the end" },
];

interface DecideProps {
  clip: ClipRecord;
  /** Another save of the moment before it. */
  again: boolean;
  mark: Mark | null;
  sum: Tally;
  leftOut: string | null;
  field: RefObject<HTMLInputElement | null>;
  onAct: (mark: Mark) => void;
  onName: (clip: ClipRecord, name: string) => void;
  /** Enter in the name field. */
  onNamed: () => void;
}

export function Decide({ clip, again, mark, sum, leftOut, field, onAct, onName, onNamed }: DecideProps) {
  return (
    <section className="night-side" aria-label="This clip">
      <NameField key={clip.id} clip={clip} field={field} onName={onName} onEnter={onNamed} />
      <p className="night-facts" title={clip.game_name}>
        <span className="cut">{clip.game_name},</span>
        <span>
          {" "}
          {timeOfDay(playedAt(clip))}, {clock(clip.duration_ms)}
        </span>
      </p>
      {/* Both keep their place when there is nothing in them: the buttons stay where they are. */}
      <div
        className="night-light"
        title={clip.is_hdr ? "How bright the clip is, from start to end. Amber: only an HDR screen shows it" : undefined}
      >
        <LightStrip clip={clip} bars={48} height={16} />
      </div>
      <p className="night-again">{again && "The same moment as the one before"}</p>
      <div className="night-acts" role="group" aria-label="What becomes of it">
        {ACTS.map((a) => (
          <button
            key={a.mark}
            type="button"
            aria-pressed={mark === a.mark}
            aria-keyshortcuts={a.key}
            onClick={() => onAct(a.mark)}
          >
            <span className="night-cap">
              <Icon name={a.icon} />
            </span>
            <b>{a.label}</b>
            <small>{a.note}</small>
          </button>
        ))}
      </div>
      <p className="night-sofar">{soFar(sum)}</p>
      <p className="night-help">
        Type to name the clip. <kbd>←</kbd> goes back, <kbd>→</kbd> goes on without deciding, <kbd>Space</kbd> stops
        the film.
      </p>
      {leftOut && <p className="night-help">{leftOut}</p>}
    </section>
  );
}

interface NameFieldProps {
  clip: ClipRecord;
  field: RefObject<HTMLInputElement | null>;
  onName: (clip: ClipRecord, name: string) => void;
  onEnter: () => void;
}

/** Whatever takes one away from the field or the clip keeps the name as it was typed. */
function NameField({ clip, field, onName, onEnter }: NameFieldProps) {
  const own = ownName(clip) ?? "";
  const keep = useRef((_: string) => {});
  keep.current = (text) => {
    if (text.trim() !== own) onName(clip, text);
  };
  useEffect(() => {
    const input = field.current;
    return () => {
      if (input) keep.current(input.value);
    };
  }, [field]);
  return (
    <form
      onSubmit={(e) => {
        e.preventDefault();
        keep.current(field.current?.value ?? own);
        onEnter();
      }}
    >
      <input
        ref={field}
        className="night-name"
        defaultValue={own}
        aria-label="Name of the clip"
        title={own || undefined}
        placeholder="Name it"
        maxLength={200}
        spellCheck={false}
        autoComplete="off"
        onBlur={(e) => keep.current(e.currentTarget.value)}
      />
    </form>
  );
}
