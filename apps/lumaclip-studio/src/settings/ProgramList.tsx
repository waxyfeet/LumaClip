// Lists in Settings: of programs (picked, or typed), and of words in window titles.
import { useEffect, useRef, useState, type ReactNode } from "react";
import { listRunningPrograms, pickProgram, resolveProgramPath } from "../api";
import { Icon } from "../kit/icons";
import { Menu } from "../kit/Popover";
import { dismissToast, sentence, toast } from "../state/toasts";
import type { RunningProgram } from "../types";
import {
  exeEntryFileName,
  isExePathEntry,
  isUnidentifiedExeEntry,
  parseExeEntry,
  programName,
  withoutProgram,
  withProgram,
} from "../utils/settings";
import { useForm } from "./form";

type Edit = (list: string[]) => string[];

/** What was taken out can be put back for as long as the notice stands there. */
function useUndo(change: (edit: Edit) => void) {
  const notice = useRef<number | null>(null);
  useEffect(
    () => () => {
      // Once the dialog is gone there is no list to put it back into.
      if (notice.current !== null) dismissToast(notice.current);
    },
    []
  );
  return (name: string, putBack: Edit) => {
    notice.current = toast(`${name} is off the list`, {
      key: "set-list",
      action: { label: "Undo", run: () => change(putBack) },
    });
  };
}

interface EntriesProps {
  entries: readonly { key: string; name: string; more?: string; warning?: string }[];
  empty: string;
  onRemove: (key: string) => void;
}

function Entries({ entries, empty, onRemove }: EntriesProps) {
  if (entries.length === 0) return <p className="small dim">{empty}</p>;
  return (
    <ul className="set-entries">
      {entries.map((e) => (
        <li key={e.key} data-warning={e.warning ? true : undefined} title={e.warning}>
          <span className="cut" title={e.warning ?? e.key}>
            {e.name}
            {e.more && <small> {e.more}</small>}
          </span>
          <button type="button" aria-label={`Remove ${e.name}`} title="Remove" onClick={() => onRemove(e.key)}>
            <Icon name="close" size={14} />
          </button>
        </li>
      ))}
    </ul>
  );
}

interface AddLineProps {
  label: string;
  placeholder: string;
  /** Gives back what is left in the field: nothing once it is on the list. */
  onAdd: (typed: string) => Promise<string>;
  busy?: boolean;
  children?: ReactNode;
}

/** Typed entries count with Enter, with the button, and when one goes on to something else. */
function AddLine({ label, placeholder, onAdd, busy, children }: AddLineProps) {
  const [typed, setTyped] = useState("");
  const add = async () => {
    if (typed.trim() && !busy) setTyped(await onAdd(typed));
  };
  return (
    <div
      className="set-add"
      onBlur={(e) => {
        if (!e.currentTarget.contains(e.relatedTarget)) void add();
      }}
    >
      <input
        type="text"
        spellCheck={false}
        aria-label={label}
        placeholder={placeholder}
        value={typed}
        disabled={busy}
        onChange={(e) => setTyped(e.target.value)}
        onKeyDown={(e) => {
          if (e.key !== "Enter") return;
          e.preventDefault();
          void add();
        }}
      />
      <button type="button" className="set-value" disabled={!typed.trim() || busy} onClick={() => void add()}>
        {busy ? "Looking" : "Add"}
      </button>
      {children}
    </div>
  );
}

interface ProgramListProps {
  /** What the list is, for a screen reader. */
  label: string;
  entries: readonly string[];
  change: (edit: Edit) => void;
  /** Said when nothing is on it. */
  empty: string;
  /**
   * An entry can mean one program at one place. Otherwise every program of that name is
   * meant, wherever it lies.
   */
  keepsPath?: boolean;
  /** Called with what was added; gives back what else that did. */
  onAdded?: (entry: string) => string | null;
}

/** The one editor for all lists of programs. */
export function ProgramList({ label, entries, change, empty, keepsPath = false, onAdded }: ProgramListProps) {
  const { checkWith } = useForm();
  const undo = useUndo(change);
  const button = useRef<HTMLButtonElement>(null);
  const [running, setRunning] = useState<RunningProgram[] | null>(null);
  const [busy, setBusy] = useState(false);
  const [said, setSaid] = useState<{ text: string; bad: boolean } | null>(null);
  const fail = (text: string) => setSaid({ text, bad: true });

  const put = (entry: string, note: string | null = null) => {
    change((list) => withProgram(list, entry));
    const more = onAdded?.(entry) ?? null;
    const text = [note, more].filter(Boolean).join(" ");
    setSaid(text ? { text, bad: false } : null);
  };

  /** Gives back what stays in the field. */
  const add = async (typed: string): Promise<string> => {
    const entry = parseExeEntry(typed);
    if (!entry) {
      fail(
        /^\W*unknown(\.exe)?\W*$/i.test(typed)
          ? '"unknown.exe" is what LumaClip calls every program Windows does not tell it about. It would mean all of them.'
          : "Write the name of the program's file, like MyGame.exe, or its whole path."
      );
      return typed;
    }
    if (!keepsPath) {
      const file = exeEntryFileName(entry);
      put(file, isExePathEntry(entry) ? `This means every program called ${file}, wherever it lies.` : null);
      return "";
    }
    if (!isExePathEntry(entry)) {
      put(entry);
      return "";
    }
    // As Windows names the program when it runs (without mapped drives and links), and a
    // slip of the pen is caught now: an entry that never fits would not show it.
    setBusy(true);
    try {
      const real = await checkWith(resolveProgramPath(entry));
      put(
        real.path,
        real.verified
          ? null
          : `${exeEntryFileName(real.path)} is on the list as you wrote it, but could not be looked at. Is the drive connected?`
      );
      return "";
    } catch (e) {
      fail(sentence(e));
      return typed;
    } finally {
      setBusy(false);
    }
  };

  const look = async () => {
    try {
      const path = await pickProgram();
      if (path) await add(path);
    } catch (e) {
      fail(`No program could be chosen: ${sentence(e)}`);
    }
  };

  return (
    <div role="group" aria-label={label}>
      <Entries
        empty={empty}
        entries={entries.map((entry) => ({
          key: entry,
          name: isExePathEntry(entry) ? exeEntryFileName(entry) : programName(entry),
          more: isExePathEntry(entry) ? entry.slice(0, -exeEntryFileName(entry).length - 1) : undefined,
          warning: isUnidentifiedExeEntry(entry)
            ? "This name stands for every program Windows does not tell LumaClip about, many games among them. Take it off the list."
            : undefined,
        }))}
        onRemove={(entry) => {
          change((list) => withoutProgram(list, entry));
          setSaid(null);
          undo(programName(entry), (list) => withProgram(list, entry));
        }}
      />
      <AddLine
        label={`Add to "${label}"`}
        placeholder={keepsPath ? "MyGame.exe, or its whole path" : "Program.exe"}
        onAdd={add}
        busy={busy}
      >
        <button
          ref={button}
          type="button"
          className="set-value"
          aria-haspopup="menu"
          aria-expanded={running !== null}
          onClick={() =>
            running
              ? setRunning(null)
              : void listRunningPrograms()
                  .then(setRunning)
                  .catch((e) => fail(`The running programs could not be listed: ${sentence(e)}`))
          }
        >
          Running now
          <Icon name="down" size={15} />
        </button>
        <button type="button" className="set-value" onClick={() => void look()}>
          <Icon name="folder" size={16} />
          Look for it
        </button>
      </AddLine>
      {said && (
        <p className={said.bad ? "small bad" : "small soft"} role={said.bad ? "alert" : "status"}>
          {said.text}
        </p>
      )}
      {running && (
        <Menu
          anchor={button}
          align="right"
          label="Programs that are running"
          onClose={() => setRunning(null)}
          items={running.map((p) => ({
            label: p.name,
            note: exeEntryFileName(p.path),
            disabled: withProgram(entries, keepsPath ? p.path : exeEntryFileName(p.path)).length === entries.length,
            run: () => void add(p.path),
          }))}
          foot={running.length === 0 ? "No other program has a window right now." : undefined}
        />
      )}
    </div>
  );
}

/** Words in the titles of windows. */
export function WordList({
  label,
  entries,
  change,
}: {
  label: string;
  entries: readonly string[];
  change: (edit: Edit) => void;
}) {
  const undo = useUndo(change);
  const same = (a: string, b: string) => a.trim().toLowerCase() === b.trim().toLowerCase();
  const put = (list: string[], word: string) => (list.some((w) => same(w, word)) ? list : [...list, word]);
  return (
    <div role="group" aria-label={label}>
      <Entries
        empty="No words: only the programs above count."
        entries={entries.map((word) => ({ key: word, name: word }))}
        onRemove={(word) => {
          change((list) => list.filter((w) => !same(w, word)));
          undo(`"${word}"`, (list) => put(list, word));
        }}
      />
      <AddLine
        label={`Add to "${label}"`}
        placeholder="A word or two"
        onAdd={async (typed) => {
          change((list) => put(list, typed.trim()));
          return "";
        }}
      />
    </div>
  );
}
