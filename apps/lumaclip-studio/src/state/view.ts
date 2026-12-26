// Which screen is open, and what lies on top of it.
import { createStore, useStore } from "./store";

export type Screen =
  | { name: "library" }
  /** One clip in the editor. */
  | { name: "editor"; clipId: string }
  /** "Go through the night": the clips of one evening, by its key (utils/evenings.ts). */
  | { name: "night"; evening: string }
  /** One screenshot. */
  | { name: "shot"; id: string };

/** The parts of Settings, in their order. */
export type SettingsPart =
  | "recording"
  | "sound"
  | "keys"
  | "sharing"
  | "storage"
  | "privacy"
  | "rare";

export interface View {
  screen: Screen;
  /** Settings lie on top of the screen: at the start, at a part, or at one row (its id). */
  settings: { part: SettingsPart | null; row: string | null } | null;
  /** The panel behind the status light. */
  recorder: boolean;
  /** The first-start page. */
  start: boolean;
}

export const view = createStore<View>({
  screen: { name: "library" },
  settings: null,
  recorder: false,
  start: false,
});

export const useView = <S>(select: (v: View) => S): S => useStore(view, select);

/**
 * Whether another screen can be opened just like that: nothing lies in front of it, and no
 * night is being gone through, whose decisions are carried out at its end.
 */
export const canLeave = ({ screen, settings, start }: View) => !settings && !start && screen.name !== "night";

const change = (part: Partial<View>) => view.set((now) => ({ ...now, ...part }));

export const openLibrary = () => change({ screen: { name: "library" }, recorder: false });
export const openClip = (clipId: string) =>
  change({ screen: { name: "editor", clipId }, recorder: false });
export const openNight = (evening: string) =>
  change({ screen: { name: "night", evening }, recorder: false });
export const openShot = (id: string) => change({ screen: { name: "shot", id }, recorder: false });
export const openSettings = (part: SettingsPart | null = null, row: string | null = null) =>
  change({ settings: { part, row }, recorder: false });
export const closeSettings = () => change({ settings: null });
export const showRecorder = (recorder: boolean) => change({ recorder });
export const showStart = (start: boolean) => change({ start, settings: null, recorder: false });
