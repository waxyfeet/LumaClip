// Settings: every row in one column, a search over them, and a foot that says what Save does.
import { useEffect, useLayoutEffect, useMemo, useRef, useState } from "react";
import { getAutostart, getStorageOutlook } from "../api";
import { Dialog } from "../kit/Dialog";
import { Segmented } from "../kit/controls";
import { Icon } from "../kit/icons";
import { useKeys } from "../kit/keys";
import { whyForGood } from "../library/words";
import { SentenceList } from "../start/SentenceList";
import { sentences, type PartId } from "../start/sentences";
import { readConfig, useHardware } from "../state/config";
import { ask } from "../state/question";
import { startRecorderAgain, useHealth } from "../state/recorder";
import { sentence, toast } from "../state/toasts";
import { closeSettings, showStart, type SettingsPart } from "../state/view";
import type { AppConfig } from "../types";
import { count } from "../utils/format";
import {
  chosenScreen,
  evaluateRamBudget,
  replayFileBytes,
  roughSize,
  typicalReplayMemoryBytes,
} from "../utils/recording";
import { pathProblem } from "./controls";
import { nameBefore, useMicrophones, useScreens } from "./devices";
import { findRows } from "./find";
import { FormProvider, useForm, useSaveButton, useSettingsForm, type Form } from "./form";
import { KeysPart } from "./KeysPart";
import { Nav } from "./Nav";
import { PrivacyPart } from "./PrivacyPart";
import { RarePart } from "./RarePart";
import { RecordingPart } from "./RecordingPart";
import { RowsProvider, type Rows } from "./Row";
import { isRow, rowOf, type RowId } from "./rows";
import { SharingPart } from "./SharingPart";
import { SoundPart } from "./SoundPart";
import { StoragePart, useOutlook } from "./StoragePart";
import { focusRow, useColumn } from "./useColumn";
import { changesText, limitQuestion, listed, mayTakeMore, rowOfError, summary, waitingText } from "./words";
import "./settings.css";

/** A row that was asked for stays marked at least this long, and then until the next move. */
const NOTICED_MS = 1500;

export const SETTINGS_MODE_KEY = "lumaclip.settings.mode";
export type SettingsMode = "simple" | "advanced";

/**
 * Advanced unless Simple was chosen: it is the page that was there before there were two, and
 * who knows it finds it again after an update.
 */
export function readSettingsMode(): SettingsMode {
  try {
    const saved = typeof window !== "undefined" ? window.localStorage?.getItem(SETTINGS_MODE_KEY) : null;
    return saved === "simple" ? "simple" : "advanced";
  } catch {
    return "advanced";
  }
}

export function writeSettingsMode(mode: SettingsMode): void {
  try {
    if (typeof window !== "undefined") window.localStorage?.setItem(SETTINGS_MODE_KEY, mode);
  } catch {
    // Ignore storage failures in restricted or non-browser environments.
  }
}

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

/**
 * Less room, or another drive, can mean that clips go: that is said, and asked. Null: by the
 * time it was known how many, `draftNow` had another limit or folder.
 */
async function agreesToLimit({ saved, draft }: Form, draftNow = () => draft): Promise<boolean | null> {
  if (!mayTakeMore(saved, draft)) return true;
  const { max_unstarred_storage_gb: gb, clips_dir } = draft.buffer;
  const outlook = await getStorageOutlook(gb, clips_dir);
  const { buffer } = draftNow();
  if (buffer.max_unstarred_storage_gb !== gb || buffer.clips_dir !== clips_dir) return null;
  return outlook.over_count === 0 || ask(limitQuestion(outlook, gb));
}

export function Settings({ part, row }: { part: SettingsPart | null; row: string | null }) {
  const { form, failed, save } = useSettingsForm();
  const { column, current, follow, show } = useColumn();
  const search = useRef<HTMLInputElement>(null);
  const focusSearch = useRef(false);
  const asked = isRow(row) ? row : null;
  const [mode, setMode] = useState<SettingsMode>(() => (part || asked ? "advanced" : readSettingsMode()));
  const [openPart, setOpenPart] = useState<PartId | null>(null);
  const [query, setQuery] = useState("");
  const [isRareOpen, setRareOpen] = useState(false);
  const [isMarked, setMarked] = useState(false);
  const [problem, setProblem] = useState<Problem | null>(null);
  const [isSaving, setSaving] = useState(false);
  const [goal, setGoal] = useState<{ part: SettingsPart; row: RowId | null } | null>(null);
  const isReady = form !== null;

  const chooseMode = (next: SettingsMode) => {
    setMode(next);
    writeSettingsMode(next);
    if (next === "advanced") setOpenPart(null);
  };
  const openSearch = () => {
    if (mode !== "advanced") {
      focusSearch.current = true;
      setOpenPart(null);
      setMode("advanced");
      return;
    }
    search.current?.focus();
    search.current?.select();
  };

  useLayoutEffect(() => {
    if (mode !== "advanced" || !focusSearch.current) return;
    focusSearch.current = false;
    search.current?.focus();
    search.current?.select();
  }, [mode]);

  useEffect(() => {
    if (!part && !asked) return;
    const targetPart = asked ? rowOf(asked).part : part!;
    setMode("advanced");
    setOpenPart(null);
    setQuery("");
    setGoal({ part: targetPart, row: asked });
    setMarked(asked !== null);
    if (targetPart === "rare" && !asked) setRareOpen(true);
  }, [part, asked]);
  useLayoutEffect(() => {
    if (!isReady || !goal || mode !== "advanced") return;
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
    setSaving(false);
    if (!wrong.row) return;
    const targetPart = rowOf(wrong.row).part;
    setMode("advanced");
    setOpenPart(null);
    if (targetPart === "rare") setRareOpen(true);
    setQuery("");
    setGoal({ part: targetPart, row: wrong.row });
  };

  /**
   * `now`: also what would wait for the next game, at the price of what is kept ready.
   * `missing`: why a program that was typed is not on its list.
   */
  const saveAll = async (now: boolean, missing: string | null) => {
    if (!form || isSaving) return;
    const wrong = typedProblem(form.draft);
    if (wrong) return tell(wrong);
    setSaving(true);
    setProblem(null);
    try {
      if (!(await agreesToLimit(form))) return setSaving(false);
      await save();
    } catch (e) {
      const text = sentence(e);
      return tell({ row: rowOfError(text), text });
    }
    if (missing) {
      tell({ row: null, text: `Everything is saved, except the program you typed: ${missing}` });
    } else {
      closeSettings();
      toast("Settings saved");
    }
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
  const button = useSaveButton(form?.isChecking ?? false, (now, waited) =>
    void saveAll(now, waited ? (form?.checkFailed ?? null) : null)
  );

  const leave = async (then: () => void = closeSettings) => {
    if (isSaving) return;
    button.forget();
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
      if (key === "Ctrl+F") return openSearch(), true;
      if (key === "Escape" && mode === "simple" && openPart !== null) return setOpenPart(null), true;
      if (key === "Escape" && mode === "advanced" && query) return setQuery(""), true;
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
      <div className="set-head" data-mode={mode}>
        <strong aria-hidden="true">Settings</strong>
        <div className="set-mode">
          <Segmented
            label="Settings mode"
            value={mode}
            onChange={chooseMode}
            options={[
              { value: "simple", label: "Simple" },
              { value: "advanced", label: "Advanced" },
            ]}
          />
        </div>
        <div className="set-head-right">
          {mode === "simple" ? (
            <button
              type="button"
              className="set-find-trigger"
              title="Switch to Advanced search (Ctrl+F)"
              onClick={openSearch}
            >
              <Icon name="search" size={15} />
              <span>Find a setting</span>
              <kbd>Ctrl F</kbd>
            </button>
          ) : (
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
          )}
          <button type="button" className="btn plain square" aria-label="Close" title="Close" onClick={() => void leave()}>
            <Icon name="close" />
          </button>
        </div>
      </div>
      {mode === "simple" ? (
        <div className="set-simple-body">
          {!form && failed && (
            <p className="set-none">
              The settings could not be read: {failed}{" "}
              <button type="button" className="link" onClick={() => void readConfig().catch(console.error)}>
                Try again
              </button>
            </p>
          )}
          {editing && (
            <FormProvider value={editing}>
              <SimpleSettings
                open={openPart}
                onOpenChange={setOpenPart}
                onShowStart={() => void leave(() => showStart(true))}
              />
            </FormProvider>
          )}
        </div>
      ) : (
        <>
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
        </>
      )}
      <Foot
        form={form}
        problem={problem}
        saving={isSaving || button.waits}
        onSave={button.press}
        onCancel={() => void leave()}
      />
    </Dialog>
  );
}

function SimpleSettings({
  open,
  onOpenChange,
  onShowStart,
}: {
  open: PartId | null;
  onOpenChange: (part: PartId | null) => void;
  onShowStart: () => void;
}) {
  const { draft, autostart } = useForm();
  const { card } = useHardware();
  const screens = useScreens();
  const microphones = useMicrophones();
  const room = draft.buffer;
  const outlook = useOutlook(room.max_unstarred_storage_gb, room.clips_dir);
  const screen = chosenScreen(draft.video, screens ?? []);
  const screenHeight = screen?.height ?? null;
  const id = draft.audio.mic_device_id;
  const microphone = id
    ? (microphones?.find((m) => m.id === id)?.name ?? `${nameBefore(id) ?? "the one I chose"} (not connected)`)
    : null;
  const said = sentences(draft, {
    microphone,
    startsWithWindows: draft.start_with_windows && !autostart?.blocked_by_windows,
    forGood: outlook && whyForGood(outlook),
  });

  const onDisk = room.storage_mode === "disk_circular";
  const totalRamBytes = card?.total_ram_bytes ?? 0;
  const ramBudget = evaluateRamBudget(draft, room.replay_duration_secs, screenHeight, totalRamBytes);
  const typicalBytes = typicalReplayMemoryBytes(draft, screenHeight);
  const replayAdvisory = !onDisk ? (ramBudget.hardCapNotice ?? ramBudget.softWarning) : null;
  const replayMeta = (
    <>
      <p className="set-simple-meta num">
        {onDisk
          ? `Disk · fixed file of ${roughSize(replayFileBytes(draft))} · minimal RAM`
          : totalRamBytes > 0
            ? `RAM · up to ${roughSize(ramBudget.estimatedMaxBytes)} of ${roughSize(totalRamBytes)} memory · typically ~${roughSize(typicalBytes)}`
            : `RAM · up to ${roughSize(ramBudget.estimatedMaxBytes)} memory · typically ~${roughSize(typicalBytes)}`}
      </p>
      {replayAdvisory && (
        <p className="set-advisory" role="status">
          <Icon name="warning" size={15} />
          <span>{replayAdvisory}</span>
        </p>
      )}
    </>
  );

  return (
    <>
      <SentenceList
        variant="settings"
        said={said}
        open={open}
        onOpenChange={onOpenChange}
        screenHeight={screenHeight}
        microphones={microphones ?? []}
        outlook={outlook}
        replayMeta={replayMeta}
      />
      <div className="set-simple-foot">
        <span>Want to check your mic and save a test clip?</span>
        <button type="button" className="link small" onClick={onShowStart}>
          Run setup test
        </button>
      </div>
    </>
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

/** The first start asks the same. */
export { agreesToLimit };
