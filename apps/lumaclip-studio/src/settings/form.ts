// The settings as the dialog holds them: changed here first, and saved as a whole.
import { createContext, useCallback, useContext, useEffect, useLayoutEffect, useMemo, useRef, useState } from "react";
import { getAutostart } from "../api";
import { readConfig, saveConfigEdits, useConfig } from "../state/config";
import { sentence } from "../state/toasts";
import type { AppConfig, AutostartState } from "../types";
import { mergeSettings } from "../utils/settings";
import { changedRows } from "./normal";
import type { RowId } from "./rows";

export interface Form {
  /** The settings as they are. */
  saved: AppConfig;
  /** What the rows show. */
  draft: AppConfig;
  /** The rows that are set to something else than what is saved. */
  changed: RowId[];
  /** `saved`: the settings as they are at that moment. */
  change: (edit: (draft: AppConfig, saved: AppConfig) => void) => void;
  /** Something that was typed is still being looked at: Save waits for it. */
  isChecking: boolean;
  /** Why something of that did not get onto its list. */
  checkFailed: string | null;
  checkWith: <T>(work: Promise<T>) => Promise<T>;
  /** Start with Windows as Windows sees it; null while that is not known. */
  autostart: AutostartState | null;
}

const FormContext = createContext<Form | null>(null);
export const FormProvider = FormContext.Provider;

export function useForm(): Form {
  const form = useContext(FormContext);
  if (!form) throw new Error("A row of Settings stands outside the dialog");
  return form;
}

/** One setting that is changed by one control. */
export function useField<T>(read: (c: AppConfig) => T, write: (draft: AppConfig, value: T) => void) {
  const { draft, change } = useForm();
  return [read(draft), (value: T) => change((d) => write(d, value))] as const;
}

/**
 * Save, also when it is pressed while something that was typed is still being looked at:
 * then it comes after that, however it ends, once the page has the outcome.
 */
export function useSaveButton(isChecking: boolean, save: (now: boolean, waited: boolean) => void) {
  const [wish, setWish] = useState<{ now: boolean } | null>(null);
  useEffect(() => {
    if (!wish || isChecking) return;
    setWish(null);
    save(wish.now, true);
  });
  return {
    waits: wish !== null,
    press: (now: boolean) => (isChecking ? setWish({ now }) : save(now, false)),
    forget: () => setWish(null),
  };
}

/** Without the spaces around what was typed, and without a path where none was typed. */
function withCleanPaths(draft: AppConfig): AppConfig {
  const { buffer, ffmpeg_path } = draft;
  return {
    ...draft,
    ffmpeg_path: ffmpeg_path?.trim() || null,
    buffer: { ...buffer, clips_dir: buffer.clips_dir.trim(), ring_dir: buffer.ring_dir?.trim() || null },
  };
}

/**
 * Null until the settings have been read. While the dialog is open the recorder, the tray
 * and other parts of the window change settings too: what was not touched here follows them.
 */
export function useSettingsForm() {
  const live = useConfig();
  const [autostart, setAutostart] = useState<AutostartState | null>(null);
  const [failed, setFailed] = useState<string | null>(null);
  const [held, setHeld] = useState<Pick<Form, "saved" | "draft"> | null>(() =>
    live ? { saved: live, draft: live } : null
  );

  const readAutostart = useCallback(async () => {
    try {
      const now = await getAutostart();
      setAutostart((was) => (was && JSON.stringify(was) === JSON.stringify(now) ? was : now));
    } catch (e) {
      console.error(e);
    }
  }, []);
  useEffect(() => {
    readConfig().catch((e) => setFailed(sentence(e)));
    void readAutostart();
    // It can be switched in Task Manager while the dialog waits behind it.
    const returned = () => void readAutostart();
    window.addEventListener("focus", returned);
    return () => window.removeEventListener("focus", returned);
  }, [readAutostart]);

  // Windows has the last word on what starts with it: the dialog shows that and not what
  // was once written down. At once: the end of a save must not come in between.
  const isOn = autostart?.on;
  useLayoutEffect(() => {
    if (!live) return;
    const saved = isOn === undefined ? live : { ...live, start_with_windows: isOn };
    setHeld((h) => ({ saved, draft: h ? mergeSettings(h.saved, h.draft, saved) : saved }));
  }, [live, isOn]);

  const change = useCallback((edit: (draft: AppConfig, saved: AppConfig) => void) => {
    setHeld((h) => {
      if (!h) return h;
      const draft = structuredClone(h.draft);
      edit(draft, h.saved);
      return { ...h, draft };
    });
  }, []);

  const [checks, setChecks] = useState({ running: 0, failed: null as string | null });
  const checkWith = useCallback(<T,>(work: Promise<T>) => {
    setChecks((c) => ({ running: c.running + 1, failed: c.running > 0 ? c.failed : null }));
    const ended = (failed: string | null) =>
      setChecks((c) => ({ running: c.running - 1, failed: failed ?? c.failed }));
    work.then(
      () => ended(null),
      (e) => ended(sentence(e))
    );
    return work;
  }, []);

  const form = useMemo<Form | null>(
    () =>
      held && {
        ...held,
        changed: changedRows(held.saved, held.draft),
        change,
        isChecking: checks.running > 0,
        checkFailed: checks.failed,
        checkWith,
        autostart,
      },
    [held, change, checks, checkWith, autostart]
  );

  const latest = useRef(held);
  latest.current = held;
  /**
   * Saves everything, as it stands now or as it stood in `now`. When it fails, the dialog
   * shows again what is really set.
   */
  const save = useCallback(async (now: Pick<Form, "saved" | "draft"> | null = latest.current) => {
    if (!now) return;
    const { start_with_windows: on } = now.draft;
    const isStartChanged = on !== now.saved.start_with_windows;
    // From here on a change is one of what was just saved: it may have been put back since.
    const isSaved = () => {
      if (isStartChanged) setAutostart((was) => was && { ...was, on });
      setHeld((h) => h && { ...h, saved: mergeSettings(now.saved, now.draft, h.saved) });
    };
    try {
      await saveConfigEdits(now.saved, withCleanPaths(now.draft), isSaved);
      if (isStartChanged) await readAutostart();
    } catch (e) {
      await Promise.all([readConfig().catch(console.error), readAutostart()]);
      throw e;
    }
  }, [readAutostart]);

  return { form, failed, save };
}
