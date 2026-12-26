import { useEffect, useRef, useState } from "react";
import { Icon } from "../kit/icons";
import { useKeys } from "../kit/keys";
import { findSettings } from "../settings/find";
import { openSettings } from "../state/view";
import { count } from "../utils/format";
import { goTo, memory, move, place, usePlace } from "./place";
import type { Shelf } from "./shelf";

const FIELD = "lib-find";
export const goToSearch = () => {
  const field = document.getElementById(FIELD) as HTMLInputElement | null;
  field?.focus();
  field?.select();
};

/** The first clip that was found, else the first screenshot. */
function goToFirst() {
  const card = memory.rows.flatMap((r) => r.keys).find((k) => !k.startsWith("save-"));
  if (card) goTo(card);
  else document.querySelector<HTMLElement>("[data-shot]")?.focus();
}

/** Finds clips and screenshots while the user types, and settings by their name. */
export function Find({ shelves }: { shelves: readonly Shelf[] }) {
  const clips = shelves.reduce((sum, s) => sum + s.clips.length, 0);
  const shots = shelves.reduce((sum, s) => sum + s.shots.length, 0);
  const query = usePlace((p) => p.query);
  const [typing, setTyping] = useState(false);
  const [at, setAt] = useState(-1);
  const box = useRef<HTMLDivElement>(null);
  const looking = query.trim() !== "";
  const settings = looking && typing ? findSettings(query).slice(0, 3) : [];
  useEffect(() => setAt(-1), [query]);

  const leave = () => {
    move({ query: "" });
    (document.activeElement as HTMLElement | null)?.blur();
    const { current } = place.get();
    if (current) goTo(current);
  };
  const openSetting = (nr: number) => openSettings(settings[nr].part, settings[nr].row);

  useKeys(
    (key) => {
      if (key === "Escape") leave();
      else if (key === "ArrowDown" && at < settings.length - 1) setAt(at + 1);
      else if (key === "ArrowUp" && at >= 0) setAt(at - 1);
      else if (key === "Enter" && at >= 0) openSetting(at);
      else if (key === "Enter" && clips + shots === 0 && settings.length > 0) openSetting(0);
      else if (key === "Enter" || key === "ArrowDown") goToFirst();
      else return false;
      return true;
    },
    { whileTyping: true, active: typing }
  );

  return (
    <div
      ref={box}
      className="lib-find"
      onFocus={() => setTyping(true)}
      onBlur={(e) => !box.current?.contains(e.relatedTarget) && setTyping(false)}
    >
      <label className="search">
        <Icon name="search" />
        <input
          id={FIELD}
          type="search"
          value={query}
          placeholder="Find a clip, a game or a setting"
          aria-label="Find a clip, a game or a setting"
          aria-activedescendant={at >= 0 ? `${FIELD}-${at}` : undefined}
          aria-controls={settings.length > 0 ? `${FIELD}-settings` : undefined}
          autoComplete="off"
          spellCheck={false}
          onChange={(e) => move({ query: e.currentTarget.value })}
        />
        <span className="lib-found num" role="status">
          {/* There is room for one of them. */}
          {looking && (clips === 0 && shots > 0 ? count(shots, "screenshot") : count(clips, "clip"))}
        </span>
        {looking ? (
          <button type="button" aria-label="Empty the search" title="Empty the search (Esc)" onClick={leave}>
            <Icon name="close" size={16} />
          </button>
        ) : (
          <kbd>Ctrl F</kbd>
        )}
      </label>
      {settings.length > 0 && (
        <ul id={`${FIELD}-settings`} className="lib-settings popover" role="listbox" aria-label="Settings">
          {settings.map((s, i) => (
            <li key={`${s.part}-${s.row}`} id={`${FIELD}-${i}`} role="option" aria-selected={i === at}>
              {/* The keyboard stays in the field, which leads through these. */}
              <button type="button" tabIndex={-1} onMouseDown={(e) => e.preventDefault()} onClick={() => openSetting(i)}>
                <Icon name="gear" size={16} />
                <span className="cut">Setting: {s.name}</span>
              </button>
            </li>
          ))}
        </ul>
      )}
    </div>
  );
}
