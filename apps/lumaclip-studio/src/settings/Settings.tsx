// Settings: every row in one column, a search over them, and a foot that says what Save does.
import { useEffect, useLayoutEffect, useMemo, useRef, useState } from "react";
import { getAutostart, getStorageOutlook } from "../api";
import { Dialog } from "../kit/Dialog";
import { Icon } from "../kit/icons";
import { useKeys } from "../kit/keys";
import { readConfig } from "../state/config";
import { ask } from "../state/question";
import { startRecorderAgain, useHealth } from "../state/recorder";
import { sentence, toast } from "../state/toasts";
import { closeSettings, showStart, type SettingsPart } from "../state/view";
import type { AppConfig } from "../types";
import { count } from "../utils/format";
import { roughSize } from "../utils/recording";
import { pathProblem } from "./controls";
import { findRows } from "./find";
import { FormProvider, useSettingsForm, type Form } from "./form";
import { KeysPart } from "./KeysPart";
import { Nav } from "./Nav";
import { PrivacyPart } from "./PrivacyPart";
import { RarePart } from "./RarePart";
import { RecordingPart } from "./RecordingPart";
import { RowsProvider, type Rows } from "./Row";
import { isRow, rowOf, type RowId } from "./rows";
import { SharingPart } from "./SharingPart";
import { SoundPart } from "./SoundPart";
import { StoragePart } from "./StoragePart";
import { focusRow, useColumn } from "./useColumn";
import { changesText, isLowerLimit, listed, rowOfError, summary, waitingText } from "./words";
import "./settings.css";

/** A row that was asked for stays marked at least this long, and then until the next move. */
const NOTICED_MS = 1500;

type Problem = NonNullable<Rows["problem"]>;

/** What was typed and cannot be right, before the program is asked. */
function typedProblem({ buffer, ffmpeg_path }: AppConfig): Problem | null {
  const typed: [RowId, string | null][] = [
    ["clips-folder", pathProblem(buffer.clips_dir, false)],
    ["replay-place", buffer.storage_mode === "disk_circular" ? pathProblem(buffer.ring_dir ?? "", true) : null],
    ["ffmpeg", pathProblem(ffmpeg_path ?? "", true)],
  ];
  const wrong = typed.find(([, text]) => text !== null);
  return wrong ? { row: wrong[0], text: wrong[1] ?? "" } : null;
}

/** Less room can mean that clips go: that is said with their number, and asked. */
async function agreesToLimit({ saved, draft }: Form): Promise<boolean> {
  if (!isLowerLimit(saved, draft)) return true;
  const gb = draft.buffer.max_unstarred_storage_gb;
  const outlook = await getStorageOutlook(gb);
  if (outlook.over_count === 0) return true;
  return ask({
    title: `Use at most ${gb.toLocaleString("en")} GB?`,
    text: `The oldest ${count(outlook.over_count, "clip")} without a star (${roughSize(outlook.over_bytes)}) then ${outlook.over_count === 1 ? "goes" : "go"} to the Recycle Bin with the next clip you save. A star keeps a clip.`,
    yes: `Use at most ${gb.toLocaleString("en")} GB`,
    danger: true,
  });
}

export function Settings({ part, row }: { part: SettingsPart | null; row: string | null }) {
  const { form, failed, save } = useSettingsForm();
  const { column, current, follow, show } = useColumn();
  const search = useRef<HTMLInputElement>(null);
  const [query, setQuery] = useState("");
  const [isRareOpen, setRareOpen] = useState(false);
  const [isMarked, setMarked] = useState(false);
  const [problem, setProblem] = useState<Problem | null>(null);
  const [saving, setSaving] = useState<"no" | "waits" | "yes">("no");
  const [goal, setGoal] = useState<{ part: SettingsPart; row: RowId | null } | null>(null);
  const isReady = form !== null;

  const asked = isRow(row) ? row : null;
  useEffect(() => {
    if (!part) return;
    setQuery("");
    setGoal({ part: asked ? rowOf(asked).part : part, row: asked });
    setMarked(asked !== null);
    if (part === "rare" && !asked) setRareOpen(true);
  }, [part, asked]);
  useLayoutEffect(() => {
    if (!isReady || !goal) return;
    show(goal.part, goal.row);
    if (goal.row) focusRow(goal.row);
    setGoal(null);
  });
  useEffect(() => {
    if (!isMarked) return;
    const seen = () => setMarked(false);
    const moves = ["pointerdown", "keydown", "wheel"] as const;
    const timer = window.setTimeout(() => {
      for (const move of moves) window.addEventListener(move, seen, { once: true, passive: true });
    }, NOTICED_MS);
    return () => {
      window.clearTimeout(timer);
      for (const move of moves) window.removeEventListener(move, seen);
    };
  }, [isMarked, asked]);

  const found = useMemo(() => (query.trim() ? new Set(findRows(query).map((r) => r.id)) : null), [query]);
  const beforeSearch = useRef(0);
  const searchFor = (text: string) => {
    const box = column.current;
    if (!found && box) beforeSearch.current = box.scrollTop;
    setQuery(text);
  };
  const isSearching = found !== null;
  useLayoutEffect(() => {
    if (column.current) column.current.scrollTop = isSearching ? 0 : beforeSearch.current;
  }, [isSearching, column]);

  const tell = (wrong: Problem) => {
    setProblem(wrong);
    setSaving("no");
    if (!wrong.row) return;
    setQuery("");
    setGoal({ part: rowOf(wrong.row).part, row: wrong.row });
  };

  /** `now`: also what would wait for the next game, at the price of what is kept ready. */
  const saveAll = async (now: boolean) => {
    if (!form || saving !== "no") return;
    if (form.isChecking) return setSaving("waits");
    const wrong = typedProblem(form.draft);
    if (wrong) return tell(wrong);
    setSaving("yes");
    setProblem(null);
    try {
      if (!(await agreesToLimit(form))) return setSaving("no");
      await save();
    } catch (e) {
      const text = sentence(e);
      return tell({ row: rowOfError(text), text });
    }
    closeSettings();
    toast("Settings saved");
    if (now) void startRecorderAgain();
    if (form.draft.start_with_windows && !form.saved.start_with_windows) {
      const { blocked_by_windows } = await getAutostart();
      if (blocked_by_windows) {
        toast(
          "LumaClip does not start with Windows yet: it is switched off in Task Manager. Switch it on there, under Startup apps",
          { bad: true }
        );
      }
    }
  };
  // A program that was typed is looked at first. When it is not there, its list says so.
  const isChecking = form?.isChecking;
  useEffect(() => {
    if (saving !== "waits" || isChecking) return;
    setSaving("no");
    if (!form?.checkFailed) window.setTimeout(() => void latestSave.current(false));
  }, [saving, isChecking, form?.checkFailed]);
  const latestSave = useRef(saveAll);
  latestSave.current = saveAll;

  const leave = async (then: () => void = closeSettings) => {
    if (saving === "yes") return;
    const names = (form?.changed ?? []).map((id) => rowOf(id).name);
    const goes =
      names.length === 0 ||
      (await ask({
        title: `Leave without saving ${count(names.length, "change")}?`,
        text: `${listed(names)} ${names.length === 1 ? "stays as it was" : "stay as they were"}.`,
        yes: "Leave",
        no: "Stay here",
      }));
    if (goes) then();
  };

  useKeys(
    (key) => {
      if (key === "Ctrl+F") return search.current?.focus(), search.current?.select(), true;
      if (key === "Escape" && query) return setQuery(""), true;
      return false;
    },
    { whileTyping: true }
  );

  // What was wrong is being put right.
  const editing = useMemo<Form | null>(
    () => form && { ...form, change: (edit) => (setProblem(null), form.change(edit)) },
    [form]
  );
  const rows: Rows = { query, found, asked, isMarked, isRareOpen, setRareOpen, problem };
  return (
    <Dialog title="Settings" onClose={() => void leave()} className="settings" head={false}>
      <div className="set-head">
        <strong aria-hidden="true">Settings</strong>
        <label className="search">
          <Icon name="search" />
          <input
            ref={search}
            type="search"
            placeholder="Find a setting, like mic or folder"
            aria-label="Find a setting"
            data-autofocus={!asked || undefined}
            value={query}
            onChange={(e) => searchFor(e.target.value)}
            onKeyDown={(e) => {
              const [first] = found ? findRows(query) : [];
              if (e.key === "Enter" && first) focusRow(first.id);
            }}
          />
          <kbd>Ctrl F</kbd>
        </label>
        <button type="button" className="btn plain square" aria-label="Close" title="Close" onClick={() => void leave()}>
          <Icon name="close" />
        </button>
      </div>
      <Nav
        current={found ? null : current}
        onChoose={(chosen) => {
          setQuery("");
          if (chosen === "rare") setRareOpen(true);
          setGoal({ part: chosen, row: null });
        }}
      />
      <div ref={column} className="set-column" onScroll={follow}>
        <p className="unseen" role="status">
          {found && `${count(found.size, "setting")} found`}
        </p>
        {!form && failed && (
          <p className="set-none">
            The settings could not be read: {failed}{" "}
            <button type="button" className="link" onClick={() => void readConfig().catch(console.error)}>
              Try again
            </button>
          </p>
        )}
        {found?.size === 0 && (
          <p className="set-none">
            Nothing is called "{query.trim()}".{" "}
            <button type="button" className="link" onClick={() => setQuery("")}>
              Show all settings
            </button>
          </p>
        )}
        {editing && (
          <FormProvider value={editing}>
            <RowsProvider value={rows}>
              {!found && (
                <p className="set-summary">
                  {summary(editing.draft).map(({ text, strong }, i) => (strong ? <b key={i}>{text}</b> : text))}
                </p>
              )}
              <RecordingPart />
              <SoundPart />
              <KeysPart />
              <SharingPart />
              <StoragePart />
              <PrivacyPart />
              <RarePart onShowStart={() => void leave(() => showStart(true))} />
            </RowsProvider>
          </FormProvider>
        )}
      </div>
      <Foot
        form={form}
        problem={problem}
        saving={saving !== "no"}
        onSave={(now) => void saveAll(now)}
        onCancel={() => void leave()}
      />
    </Dialog>
  );
}

interface FootProps {
  form: Form | null;
  problem: Problem | null;
  saving: boolean;
  onSave: (now: boolean) => void;
  onCancel: () => void;
}

/** A component of its own: the recorder tells every second how much is kept. */
function Foot({ form, problem, saving, onSave, onCancel }: FootProps) {
  const health = useHealth();
  const waits = form && waitingText(form.saved, form.draft, health);
  const changes = changesText((form?.changed ?? []).map((id) => rowOf(id).name));
  return (
    <footer>
      <div className="grow">
        {problem ? (
          <p className="bad" role="alert">
            {/^everything is saved/i.test(problem.text) ? "" : "Not saved. "}
            {problem.text}
          </p>
        ) : (
          <>
            <p className="cut" title={changes}>
              {changes}
            </p>
            {waits && <p className="soft">{waits}</p>}
          </>
        )}
      </div>
      {waits && !problem && (
        <button
          type="button"
          className="btn plain"
          disabled={saving}
          title="Saves, and starts recording anew. What is kept ready now is gone then"
          onClick={() => onSave(true)}
        >
          Use it now
        </button>
      )}
      <button type="button" className="btn" onClick={onCancel}>
        Cancel
      </button>
      <button type="button" className="btn main" disabled={!changes || saving} onClick={() => onSave(false)}>
        {saving ? "Saving" : "Save"}
      </button>
    </footer>
  );
}
