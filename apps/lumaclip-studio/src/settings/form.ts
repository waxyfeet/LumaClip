// The settings as the dialog holds them: changed here first, and saved as a whole.
import { createContext, useCallback, useContext, useEffect, useMemo, useRef, useState } from "react";
import { getAutostart } from "../api";
import { config, readConfig, saveConfigEdits, useConfig } from "../state/config";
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
  change: (edit: (draft: AppConfig) => void) => void;
  /** Something that was typed is still being looked at: Save waits for it. */
  isChecking: boolean;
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
  // was once written down.
  const isOn = autostart?.on;
  useEffect(() => {
    if (!live) return;
    const saved = isOn === undefined ? live : { ...live, start_with_windows: isOn };
    setHeld((h) => ({ saved, draft: h ? mergeSettings(h.saved, h.draft, saved) : saved }));
  }, [live, isOn]);

  const change = useCallback((edit: (draft: AppConfig) => void) => {
    setHeld((h) => {
      if (!h) return h;
      const draft = structuredClone(h.draft);
      edit(draft);
      return { ...h, draft };
    });
  }, []);

  const [checks, setChecks] = useState(0);
  const checkWith = useCallback(<T,>(work: Promise<T>) => {
    setChecks((n) => n + 1);
    return work.finally(() => setChecks((n) => n - 1));
  }, []);

  const form = useMemo<Form | null>(
    () =>
      held && {
        ...held,
        changed: changedRows(held.saved, held.draft),
        change,
        isChecking: checks > 0,
        checkWith,
        autostart,
      },
    [held, change, checks, checkWith, autostart]
  );

  const latest = useRef(held);
  latest.current = held;
  /** Saves everything. When it fails, the dialog shows again what is really set. */
  const save = useCallback(async () => {
    const now = latest.current;
    const written = config.get();
    if (!now || !written) return;
    // What is written down about the start with Windows can differ from what is so: it is
    // the base here, so that saving something else never changes it.
    const base = { ...now.saved, start_with_windows: written.start_with_windows };
    try {
      await saveConfigEdits(base, now.draft);
    } catch (e) {
      await Promise.all([readConfig().catch(console.error), readAutostart()]);
      throw e;
    }
  }, [readAutostart]);

  return { form, failed, save };
}
