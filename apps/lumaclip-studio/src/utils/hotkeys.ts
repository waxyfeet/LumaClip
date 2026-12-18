import type { AppConfig } from "../types";

export type HotkeyField =
  | "save_replay"
  | "drop_marker"
  | "toggle_manual_record"
  | "toggle_replay"
  | "take_screenshot";

/** The hotkeys that may be left without a key. */
const OPTIONAL_HOTKEY_FIELDS: ReadonlySet<HotkeyField> = new Set<HotkeyField>([
  "toggle_replay",
  "take_screenshot",
]);

/** Every hotkey, in the order Settings lists them. */
const HOTKEY_FIELDS: HotkeyField[] = [
  "save_replay",
  "drop_marker",
  "toggle_manual_record",
  "toggle_replay",
  "take_screenshot",
];

export const HOTKEY_FIELD_LABELS: Record<HotkeyField, string> = {
  save_replay: "Save Replay",
  drop_marker: "Drop Highlight Pin",
  toggle_manual_record: "Toggle Manual Recording",
  toggle_replay: "Toggle Instant Replay",
  take_screenshot: "Take Screenshot",
};

const SINGLE_KEY_ALLOWED = new Set([
  "F1",
  "F2",
  "F3",
  "F4",
  "F5",
  "F6",
  "F7",
  "F8",
  "F9",
  "F10",
  "F11",
  "F12",
  "PageUp",
  "PageDown",
  "Insert",
  "Home",
  "End",
  "Pause",
  "Numpad0",
  "Numpad1",
  "Numpad2",
  "Numpad3",
  "Numpad4",
  "Numpad5",
  "Numpad6",
  "Numpad7",
  "Numpad8",
  "Numpad9",
]);

const RESERVED_COMBOS = new Set([
  "Ctrl+C",
  "Ctrl+V",
  "Ctrl+X",
  "Ctrl+Z",
  "Ctrl+Y",
  "Ctrl+A",
  "Ctrl+S",
  "Ctrl+F",
  "Ctrl+W",
  "Ctrl+T",
  "Ctrl+N",
  "Ctrl+P",
  "Alt+F4",
  "Alt+Tab",
  "Alt+Space",
  "Ctrl+Alt+Delete",
  "Ctrl+Shift+Escape",
]);

function normalizeMainKey(e: KeyboardEvent): string | null {
  const modKeys = new Set(["Control", "Alt", "Shift", "Meta"]);
  if (modKeys.has(e.key)) return null;

  const numMatch = /^Numpad([0-9])$/.exec(e.code);
  if (numMatch) {
    return `Numpad${numMatch[1]}`;
  }
  if (/^F([1-9]|1[0-2])$/i.test(e.key)) {
    return e.key.toUpperCase();
  }
  switch (e.key) {
    case " ":
      return "Space";
    case "PageUp":
    case "PageDown":
    case "Insert":
    case "Home":
    case "End":
    case "Pause":
    case "Tab":
    case "Delete":
      return e.key;
    case "ArrowUp":
      return "Up";
    case "ArrowDown":
      return "Down";
    case "ArrowLeft":
      return "Left";
    case "ArrowRight":
      return "Right";
    default:
      if (e.key.length === 1 && /^[a-z0-9]$/i.test(e.key)) {
        return e.key.toUpperCase();
      }
      return null;
  }
}

export function formatHotkeyFromEvent(e: KeyboardEvent): {
  combo?: string;
  hint?: string;
} {
  const main = normalizeMainKey(e);
  if (!main) {
    return {};
  }

  const parts: string[] = [];
  if (e.ctrlKey) parts.push("Ctrl");
  if (e.altKey) parts.push("Alt");
  if (e.shiftKey) parts.push("Shift");

  if (parts.length === 0 && !SINGLE_KEY_ALLOWED.has(main)) {
    return {
      hint: `Add Alt, Ctrl, or Shift with "${main}" so typing/movement keys aren't blocked in games. Single keys work for F1–F12, PageUp/Down, Insert, Home, End, Pause, and Numpad 0–9.`,
    };
  }

  parts.push(main);
  const combo = parts.join("+");

  // A global hotkey swallows the keystroke in every application. Shift alone with a
  // typing key is ordinary typing ("A", "!"), and the combos below are shortcuts people
  // rely on everywhere: registering them would silently break copy/paste and friends.
  const isTypingKey = /^[A-Z0-9]$/.test(main) || main === "Space" || main === "Tab";
  if (parts.length === 2 && e.shiftKey && isTypingKey) {
    return {
      hint: `"${combo}" is used for normal typing. Combine "${main}" with Ctrl or Alt instead.`,
    };
  }
  if (RESERVED_COMBOS.has(combo)) {
    return {
      hint: `"${combo}" is a standard Windows shortcut and would stop working in every other app. Pick another combination.`,
    };
  }

  return { combo };
}

export function assignExclusiveHotkey(
  hotkeys: AppConfig["hotkeys"],
  targetField: HotkeyField,
  newCombo: string
): {
  nextHotkeys: AppConfig["hotkeys"];
  swappedWithLabel: string | null;
  /** Set when nothing was changed: the action that has the key and cannot give it up. */
  takenByLabel: string | null;
} {
  const norm = newCombo.trim().toLowerCase();
  const currentTargetVal = hotkeys[targetField] ?? null;
  let swappedWith: HotkeyField | null = null;
  for (const f of HOTKEY_FIELDS) {
    if (f === targetField) continue;
    const val = hotkeys[f];
    if (val && val.trim().toLowerCase() === norm) {
      swappedWith = f;
      break;
    }
  }

  // A swap hands the other action the target's old key. An optional action can take "no
  // key" in exchange; a required one cannot, so an unset hotkey does not take its key
  // (that used to leave both on one key under a notice that said "swapped").
  if (swappedWith && !currentTargetVal && !OPTIONAL_HOTKEY_FIELDS.has(swappedWith)) {
    return {
      nextHotkeys: hotkeys,
      swappedWithLabel: null,
      takenByLabel: HOTKEY_FIELD_LABELS[swappedWith],
    };
  }

  // Typed as plain strings for the writes below; an optional hotkey may also hold null.
  const next: Partial<Record<HotkeyField, string | null>> = { ...hotkeys };
  next[targetField] = newCombo;
  if (swappedWith) {
    next[swappedWith] = currentTargetVal;
  }
  const nextHotkeys = next as AppConfig["hotkeys"];

  return {
    nextHotkeys,
    swappedWithLabel: swappedWith ? HOTKEY_FIELD_LABELS[swappedWith] : null,
    takenByLabel: null,
  };
}

export function findDuplicateHotkeys(hotkeys: AppConfig["hotkeys"]): string | null {
  const seen = new Map<string, string>();
  const entries: Array<[HotkeyField, string | null | undefined]> = HOTKEY_FIELDS.map(
    (field) => [field, hotkeys[field]]
  );
  for (const [field, val] of entries) {
    const trimmed = val?.trim();
    if (!trimmed) continue;
    const key = trimmed.toLowerCase();
    const prev = seen.get(key);
    if (prev) {
      return `"${trimmed}" is assigned to both ${prev} and ${HOTKEY_FIELD_LABELS[field]}. Each action needs a unique hotkey.`;
    }
    seen.set(key, HOTKEY_FIELD_LABELS[field]);
  }
  return null;
}
