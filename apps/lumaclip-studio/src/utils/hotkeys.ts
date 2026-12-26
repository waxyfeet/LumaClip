// The keys that work while playing: what a pressed key is called in the settings, which
// ones can be chosen, and what happens when two actions want the same one.
import type { AppConfig } from "../types";

export type HotkeyField = keyof AppConfig["hotkeys"];

export interface HotkeyAction {
  field: HotkeyField;
  name: string;
  /** What the recorder calls it when it says what is wrong with its key. */
  recorderName: string;
  /** It may be without a key. */
  optional: boolean;
}

/** Every action that has a key, in the order of Settings. */
export const HOTKEYS: readonly HotkeyAction[] = [
  { field: "save_replay", name: "Save the last minutes", recorderName: "Save clip", optional: false },
  {
    field: "save_last_30",
    name: "Save only the last 30 seconds",
    recorderName: "Save the last 30 seconds",
    optional: true,
  },
  {
    field: "toggle_manual_record",
    name: "Record until I stop",
    recorderName: "Record until I stop",
    optional: false,
  },
  { field: "drop_marker", name: "Mark this moment", recorderName: "Mark this moment", optional: false },
  { field: "take_screenshot", name: "Take a screenshot", recorderName: "Take a screenshot", optional: true },
  {
    field: "toggle_replay",
    name: "Instant Replay on and off",
    recorderName: "Instant Replay on or off",
    optional: true,
  },
];

export const hotkeyAction = (field: HotkeyField): HotkeyAction =>
  HOTKEYS.find((h) => h.field === field) as HotkeyAction;

/** What of a `KeyboardEvent` counts. */
export type KeyPress = Pick<
  KeyboardEvent,
  "key" | "code" | "keyCode" | "ctrlKey" | "altKey" | "shiftKey" | "metaKey"
> &
  Partial<Pick<KeyboardEvent, "getModifierState">>;

export interface KeyAnswer {
  /** As the settings write it ("Ctrl+Alt+K"); null: nothing can be chosen yet, or not this. */
  key: string | null;
  /** Why not this one, and what goes instead. */
  why: string | null;
}

/** Keys that nobody types with: these can be chosen alone. F12 belongs to Windows. */
const GOES_ALONE = /^(F([1-9]|1[01])|PageUp|PageDown|Insert|Home|End|Pause|PrintScreen|Numpad\d)$/;

const WHAT_GOES =
  "F1 to F11, Page Up, Page Down, Insert, Home, End, Pause, Print Screen and the number pad work alone, letters and digits together with Ctrl or Alt.";

/** Shortcuts people rely on in every program: a key that LumaClip has reaches nobody else. */
const IN_EVERY_PROGRAM = new Set([
  "Ctrl+A",
  "Ctrl+C",
  "Ctrl+F",
  "Ctrl+N",
  "Ctrl+P",
  "Ctrl+S",
  "Ctrl+T",
  "Ctrl+V",
  "Ctrl+W",
  "Ctrl+X",
  "Ctrl+Y",
  "Ctrl+Z",
  "Alt+F4",
  "Alt+Space",
  "Ctrl+Alt+Delete",
]);

const BY_NUMBER: Record<number, string> = {
  9: "Tab",
  19: "Pause",
  32: "Space",
  33: "PageUp",
  34: "PageDown",
  35: "End",
  36: "Home",
  37: "Left",
  38: "Up",
  39: "Right",
  40: "Down",
  44: "PrintScreen",
  45: "Insert",
  46: "Delete",
};

/** An input method (Japanese, Chinese, Korean) has the key; only its place is known. */
const INPUT_METHOD = 229;

/**
 * The name the recorder knows the pressed key by, or null. The recorder registers keys by
 * Windows' own numbers, and `keyCode` is that number whatever the keyboard types: the key
 * is 65 ("A") where it types "ф", and 49 ("1") where Shift makes it "!" or a French
 * keyboard "&". What it types (`key`) would only work on an English keyboard.
 */
function keyName({ keyCode, code }: KeyPress): string | null {
  if (keyCode === INPUT_METHOD) return /^(?:Key([A-Z])|Digit(\d))$/.exec(code)?.slice(1).join("") ?? null;
  if ((keyCode >= 48 && keyCode <= 57) || (keyCode >= 65 && keyCode <= 90)) {
    return String.fromCharCode(keyCode);
  }
  if (keyCode >= 96 && keyCode <= 105) return `Numpad${keyCode - 96}`;
  if (keyCode >= 112 && keyCode <= 123) return `F${keyCode - 111}`;
  return BY_NUMBER[keyCode] ?? null;
}

/** What was pressed while a key is being chosen: the key, or why it cannot be this one. */
export function readKeyPress(e: KeyPress): KeyAnswer {
  const no = (why: string): KeyAnswer => ({ key: null, why });
  if (["Control", "Alt", "AltGraph", "Shift", "Meta"].includes(e.key)) return { key: null, why: null };
  if (e.metaKey) return no("Windows keeps everything with the Windows key for itself.");
  if (e.getModifierState?.("AltGraph")) {
    return no("Alt Gr types signs like @ on many keyboards. Use the Alt key at the left.");
  }

  const name = keyName(e);
  if (/^Numpad\d$/.test(e.code) && !name?.startsWith("Numpad")) {
    return no(
      e.getModifierState?.("NumLock")
        ? "The number pad does not go together with Shift. Use Ctrl or Alt."
        : "Switch on Num Lock first. Without it the number pad has no digits."
    );
  }
  if (!name) return no(`LumaClip cannot use this key. ${WHAT_GOES}`);
  if (name === "Tab") return no("Tab switches between windows and tabs. Choose another key.");
  if (name === "F12" && !e.ctrlKey && !e.altKey) {
    return no("Windows keeps F12 for itself. F1 to F11 work, and F12 together with Ctrl or Alt.");
  }

  const key = [e.ctrlKey && "Ctrl", e.altKey && "Alt", e.shiftKey && "Shift", name].filter(Boolean).join("+");
  if (!e.ctrlKey && !e.altKey && !GOES_ALONE.test(name)) {
    return no(
      e.shiftKey
        ? `Shift and ${name} is used for typing. Press it together with Ctrl or Alt.`
        : `${name} alone is needed for typing and playing. Press it together with Ctrl or Alt.`
    );
  }
  if (IN_EVERY_PROGRAM.has(key)) {
    return no(`${key.replaceAll("+", " ")} means something in every program. Choose another key.`);
  }
  return { key, why: null };
}

const same = (a: string, b: string) => a.trim().toLowerCase() === b.trim().toLowerCase();

/** Another action that has the same key, if there is one. */
export function sharesKeyWith(hotkeys: AppConfig["hotkeys"], field: HotkeyField): HotkeyField | null {
  const key = hotkeys[field]?.trim();
  if (!key) return null;
  return HOTKEYS.find((h) => h.field !== field && same(hotkeys[h.field] ?? "", key))?.field ?? null;
}

export interface KeyChange {
  hotkeys: AppConfig["hotkeys"];
  /** This action had the key; it has the other one's old key now (or none). */
  swappedWith: HotkeyField | null;
  /** Nothing has changed: this action has the key and cannot be without one. */
  takenBy: HotkeyField | null;
}

/** Gives a key to an action. The action that had it gets the old key in exchange. */
export function giveKey(hotkeys: AppConfig["hotkeys"], field: HotkeyField, key: string): KeyChange {
  const before = hotkeys[field]?.trim() || null;
  const next: AppConfig["hotkeys"] = { ...hotkeys, [field]: key };
  const other = sharesKeyWith(next, field);
  if (!other) return { hotkeys: next, swappedWith: null, takenBy: null };
  if (!before && !hotkeyAction(other).optional) return { hotkeys, swappedWith: null, takenBy: other };
  return { hotkeys: { ...next, [other]: before }, swappedWith: other, takenBy: null };
}

/**
 * What the recorder says about the key of an action (another program has it, say), out of
 * everything it says. `key` is the one the recorder knows: a new one is only tried once
 * it is saved.
 */
export function keyWarning(field: HotkeyField, key: string, said: readonly string[]): string | null {
  const start = `${hotkeyAction(field).recorderName}: `;
  const own = said.find((text) => text.startsWith(start));
  if (own) return own.slice(start.length);
  // Otherwise the sentence names the key itself, "Alt+F1" and not the start of "Alt+F10".
  const written = key.split("+").map((part) => part.trim().replace(/\W/g, "\\$&"));
  if (written.some((part) => !part)) return null;
  const named = new RegExp(`(?<![\\w+])${written.join("[+ ]")}(?!\\w)`, "i");
  return (
    said.find(
      (text) => named.test(text) && !HOTKEYS.some((h) => text.startsWith(`${h.recorderName}: `))
    ) ?? null
  );
}
