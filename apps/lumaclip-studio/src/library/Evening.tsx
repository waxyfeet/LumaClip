import { memo, useMemo } from "react";
import { Icon } from "../kit/icons";
import { useLibrary } from "../state/library";
import { useStore } from "../state/store";
import { openNight } from "../state/view";
import { timeOfDay } from "../utils/evenings";
import { count } from "../utils/format";
import type { PendingSave } from "../utils/pendingSaves";
import { keepOnly } from "./actions";
import { Card } from "./Card";
import { whatIsMissing } from "./missing";
import { blocks, closePile, usePlace } from "./place";
import { blockId, blocksOf, clipsOf, isOpen, type Cell, type ClipCell, type Shelf } from "./shelf";
import { Shots } from "./Shots";

interface EveningProps {
  shelf: Shelf;
  name: string;
  beside: string;
  /** The first one on the page. */
  first: boolean;
  /** The first one with clips: it has the main button of the screen. */
  main: boolean;
  /** All its clips are shown: nothing is filtered. */
  whole: boolean;
  columns: number;
  /** The clips of the open pile, when it is in this evening. */
  open: readonly string[] | null;
}

/** An evening: what people call it, its clips, and its screenshots. */
export const Evening = memo(function Evening({ shelf, name, beside, first, main, whole, columns, open }: EveningProps) {
  const { evening, cells, clips, shots } = shelf;
  const parts = useMemo(() => blocksOf(cells, columns), [cells, columns]);
  const unseen = clips.filter((c) => c.reviewed_at === null).length;
  const Name = first ? "h1" : "h2";
  return (
    <section className="lib-evening" data-evening={evening}>
      <header>
        <Name>{name}</Name>
        <span className="soft cut">
          {[beside, clips.length > 0 && count(clips.length, "clip"), shots.length > 0 && count(shots.length, "screenshot")]
            .filter(Boolean)
            .join(", ")}
        </span>
        <span className="grow" />
        {whole && unseen >= 2 && <GoThrough evening={evening} main={main} />}
      </header>
      {main && whole && <Missing evening={evening} />}
      {parts.map((part, i) => (
        <Block
          key={i}
          id={blockId(evening, i)}
          cells={part}
          columns={columns}
          open={open && part.some((c) => !c.save && isOpen(c, open)) ? open : null}
        />
      ))}
      {shots.length > 0 && <Shots evening={evening} shots={shots} columns={columns} />}
    </section>
  );
});

/** Only there when something is missing: whoever looks for a moment then knows why. */
function Missing({ evening }: { evening: string }) {
  const sessions = useLibrary((l) => l.sessions);
  const text = useMemo(() => whatIsMissing(evening, sessions), [evening, sessions]);
  return text && <p className="lib-missing">{text}</p>;
}

/** The main button of the screen; while clips are selected that one is in their bar. */
function GoThrough({ evening, main }: { evening: string; main: boolean }) {
  const picking = usePlace((p) => p.picked.size > 0);
  return (
    <button
      type="button"
      className={!main ? "btn plain" : picking ? "btn" : "btn main"}
      onClick={() => openNight(evening)}
    >
      {main ? "Go through the night" : "Go through it"}
    </button>
  );
}

interface BlockProps {
  id: string;
  cells: readonly Cell[];
  columns: number;
  open: readonly string[] | null;
}

/** Some rows of cards. Far from what is in sight only their room is there, to the pixel. */
const Block = memo(function Block({ id, cells, columns, open }: BlockProps) {
  const isThere = useStore(blocks, (b) => b.has(id));
  const pileAt = open ? cells.findIndex((c) => !c.save && isOpen(c, open)) : -1;
  // The clips of an open pile stand below the whole row it is in: nothing in the row moves.
  const rowEnd = pileAt < 0 ? -1 : Math.min(cells.length, (Math.floor(pileAt / columns) + 1) * columns) - 1;
  return (
    <ul
      className={["lib-grid", !isThere && "is-far", pileAt >= 0 && "is-open"].filter(Boolean).join(" ")}
      data-block={id}
      style={{ "--rows": Math.ceil(cells.length / columns) } as React.CSSProperties}
    >
      {isThere &&
        cells.flatMap((cell, i) => {
          const card = cell.save ? (
            <SavingCard key={cell.key} save={cell.save} />
          ) : (
            <Card key={cell.key} clip={cell.clip} below={cell.below} part={i === pileAt ? "head" : undefined} />
          );
          return i === rowEnd
            ? [card, <OpenPile key="pile" pile={cells[pileAt] as ClipCell} column={pileAt % columns} />]
            : card;
        })}
    </ul>
  );
});

const NOTHING = [] as const;

/** All saves of one moment next to each other, to keep the best of them. */
function OpenPile({ pile, column }: { pile: ClipCell; column: number }) {
  const clips = clipsOf(pile);
  const title = `${clips.length} saves of this moment`;
  return (
    <li className="lib-pile" style={{ "--column": column } as React.CSSProperties}>
      <header>
        <b>{title}</b>
        <span className="soft cut">Keep the best one, or all of them.</span>
        <button type="button" className="btn plain square" aria-label="Close" title="Close (Esc)" onClick={closePile}>
          <Icon name="close" />
        </button>
      </header>
      <ul aria-label={title}>
        {clips.map((clip) => (
          <Card key={clip.id} clip={clip} below={NOTHING} part="inside" onKeep={() => void keepOnly(clip, clips)} />
        ))}
      </ul>
    </li>
  );
}

/** Stands where the clip will be, from the key to the moment it is in the list. */
function SavingCard({ save }: { save: PendingSave }) {
  return (
    <li className="lib-card is-saving" aria-busy="true">
      <div className="lib-frame">
        <span className="lib-none">Saving</span>
      </div>
      <div className="lib-strip" />
      <div className="lib-name">
        <span className="cut">Saving {save.gameName}</span>
        <time className="num">{timeOfDay(new Date(save.startedAtMs))}</time>
      </div>
      <p className="lib-under cut">You can keep playing</p>
    </li>
  );
}
