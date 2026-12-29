// How a row of Settings looks: its name and what it means at the left, one control at the
// right, and below them what is only there when it is needed.
import { createContext, useContext, type ReactNode } from "react";
import { useHardware } from "../state/config";
import type { SettingsPart } from "../state/view";
import { Icon } from "../kit/icons";
import { useForm } from "./form";
import { backToNormal, isUnusual } from "./normal";
import { PARTS, ROWS, rowOf, type RowId, type SettingsRow } from "./rows";

export interface Rows {
  /** What is searched for; empty: nothing. */
  query: string;
  /** The rows the search found; null while nothing is searched for. */
  found: ReadonlySet<string> | null;
  /** The row that was asked for from outside. */
  asked: RowId | null;
  /** It is marked, until it has been noticed. */
  isMarked: boolean;
  /** "Rarely needed" is unfolded. */
  isRareOpen: boolean;
  setRareOpen: (open: boolean) => void;
  /** Why the settings could not be saved, at the row it is about. */
  problem: { row: RowId | null; text: string } | null;
}

const RowsContext = createContext<Rows | null>(null);
export const RowsProvider = RowsContext.Provider;

function useRows(): Rows {
  const rows = useContext(RowsContext);
  if (!rows) throw new Error("A row of Settings stands outside the dialog");
  return rows;
}

/** Whether a row is on the screen right now, apart from rows that have a say of their own. */
function useIsShown() {
  const { found, asked, isRareOpen } = useRows();
  const { draft, changed } = useForm();
  const { card } = useHardware();
  return (row: SettingsRow) => {
    if (found) return found.has(row.id);
    if (row.part !== "rare" || isRareOpen || row.id === asked) return true;
    // One that has just been set back to normal does not vanish under the mouse.
    return isUnusual(row, draft, card) || changed.some((id) => id === row.id);
  };
}

interface PartProps {
  id: SettingsPart;
  /** Something that is true of all its rows. */
  foot?: string;
  children: ReactNode;
}

/** A part with its heading; without one of its rows it is not there. */
export function Part({ id, foot, children }: PartProps) {
  const { found, isRareOpen, setRareOpen } = useRows();
  const isShown = useIsShown();
  const mine = ROWS.filter((row: SettingsRow) => row.part === id);
  const shown = mine.filter(isShown).length;
  if (found && shown === 0) return null;
  const name = PARTS.find((p) => p.id === id)?.name;
  return (
    <section id={`set-${id}`} data-part={id}>
      <h2 className="row">
        {name}
        {id === "rare" && !found && (
          <button type="button" className="link small" aria-expanded={isRareOpen} onClick={() => setRareOpen(!isRareOpen)}>
            {isRareOpen ? "Hide" : shown > 0 ? `Show all ${mine.length}` : "Show"}
          </button>
        )}
      </h2>
      {children}
      {foot && !found && <p className="set-foot small dim">{foot}</p>}
    </section>
  );
}

/** A text with the words that were searched for marked in it. */
function Hits({ text }: { text: string }) {
  const { query } = useRows();
  const words = query.toLowerCase().split(/[^\p{L}\p{N}]+/u).filter(Boolean);
  if (words.length === 0) return text;
  // The same rule as the search: short words only count where a word starts.
  const like = words.map((w) => (w.length > 2 ? w.replace(/(?<=...)s$/, "") : `(?<![\\p{L}\\p{N}])${w}`));
  const at = new RegExp(`(${like.join("|")})`, "giu");
  return text.split(at).map((piece, i) => (i % 2 === 1 ? <mark key={i}>{piece}</mark> : piece));
}

interface RowProps {
  id: RowId;
  /** Where the name depends on the settings ("Save the last 2:00"). */
  name?: string;
  /** Where the settings say more than the table does; null: nothing to say. */
  note?: ReactNode;
  /** Non-blocking amber guidance (e.g., RAM usage advisory or automatic step-down). */
  advisory?: ReactNode;
  /** Something about it does not work as it is. */
  warning?: ReactNode;
  /** False: there is nothing to choose here, so it is only shown when it is asked for. */
  when?: boolean;
  /** The control. */
  children?: ReactNode;
  /** Below the row, over its whole width. */
  below?: ReactNode;
}

export function Row({ id, name, note, advisory, warning, when = true, children, below }: RowProps) {
  const row = rowOf(id);
  const { found, asked, isMarked, problem } = useRows();
  const isShown = useIsShown();
  if (!isShown(row) || (!when && !found && asked !== id)) return null;
  const text = note === undefined ? row.note : note;
  const failed = problem?.row === id ? problem.text : null;
  return (
    <div
      id={`row-${id}`}
      className="set-row"
      data-marked={(isMarked && asked === id) || undefined}
      data-failed={failed !== null || undefined}
    >
      <div className="set-text">
        <h3>
          <Hits text={name ?? row.name} />
        </h3>
        {text && <p>{typeof text === "string" ? <Hits text={text} /> : text}</p>}
        {advisory && (
          <p className="set-advisory" role="status">
            <Icon name="warning" size={15} />
            <span>{advisory}</span>
          </p>
        )}
        {(failed ?? warning) && (
          <p className="set-warning">
            <Icon name="warning" size={15} />
            <span>{failed ?? warning}</span>
          </p>
        )}
      </div>
      <Back row={row} name={name ?? row.name} />
      <div className="set-control">{children}</div>
      {below && <div className="set-below">{below}</div>}
    </div>
  );
}

/** Only at a row that is not set the way it normally is: that tells it from the others. */
function Back({ row, name }: { row: SettingsRow; name: string }) {
  const { draft, change } = useForm();
  const { card } = useHardware();
  if (!isUnusual(row, draft, card)) return null;
  return (
    <button
      type="button"
      className="set-back"
      aria-label={`${name}: back to normal, ${row.normal}`}
      title={`Back to normal: ${row.normal}`}
      onClick={() => change((d) => backToNormal(row, d, card))}
    >
      <Icon name="undo" size={16} />
    </button>
  );
}
