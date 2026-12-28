// The settings as they are saved, and the card they are for.
import { getAutostart, getConfig, getHardware, updateConfig } from "../api";
import type { AppConfig, HardwareCapabilities } from "../types";
import { mergeSettings } from "../utils/settings";
import { createStore, useStore } from "./store";
import { sentence } from "./toasts";

/** Null until they have been read once. */
export const config = createStore<AppConfig | null>(null);
export const useConfig = () => useStore(config);

export async function readConfig(): Promise<AppConfig> {
  const now = await getConfig();
  // The same settings keep the same object, so that nothing is drawn again for them.
  if (JSON.stringify(now) !== JSON.stringify(config.get())) config.set(now);
  return now;
}

/**
 * Saves what was changed from `base` to `edited` on top of the settings as they are now:
 * the recorder, the tray menu and other parts of the window change them as well. `onSaved`:
 * before the window hears of it.
 */
export async function saveConfigEdits(base: AppConfig, edited: AppConfig, onSaved?: () => void): Promise<AppConfig> {
  const next = mergeSettings(base, edited, await getConfig());
  // Every save also tells Windows whether to start LumaClip. The installer sets that too, so
  // what is written down can be out of date: saving something else leaves it as it is.
  if (edited.start_with_windows === base.start_with_windows) {
    next.start_with_windows = await getAutostart().then(
      ({ on }) => on,
      () => next.start_with_windows
    );
  }
  await updateConfig(next);
  onSaved?.();
  config.set(next);
  return next;
}

/** Changes a few settings at once, without a dialog. */
export async function changeConfig(change: (draft: AppConfig) => void): Promise<AppConfig> {
  const base = await getConfig();
  const edited = structuredClone(base);
  change(edited);
  return saveConfigEdits(base, edited);
}

export interface Hardware {
  card: HardwareCapabilities | null;
  /** Why there is none ("No NVIDIA graphics card was found"). */
  problem: string | null;
}

export const hardware = createStore<Hardware>({ card: null, problem: null });
export const useHardware = () => useStore(hardware);

export async function readHardware() {
  try {
    hardware.set({ card: await getHardware(), problem: null });
  } catch (e) {
    hardware.set({ card: null, problem: sentence(e) });
  }
}
