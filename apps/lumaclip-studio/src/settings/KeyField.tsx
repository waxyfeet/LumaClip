// Choosing a key, for Settings and for the first start.
import { useEffect, useRef, useState } from "react";
import { setHotkeysSuspended } from "../api";
import { keyCap, useKeys } from "../kit/keys";
import type { AppConfig } from "../types";
import { giveKey, hotkeyAction, readKeyPress, type HotkeyField, type KeyAnswer } from "../utils/hotkeys";

/** The program lets go of its keys for half a minute at most, so it is asked again before that. */
const ASK_AGAIN_MS = 20_000;

interface KeyFieldProps {
  field: HotkeyField;
  /** What the key does, as it is called on this screen. */
  name: string;
  hotkeys: AppConfig["hotkeys"];
  onChange: (hotkeys: AppConfig["hotkeys"], note: string | null) => void;
  /** The name of another action, for "Mark this moment has this key". */
  nameOf: (field: HotkeyField) => string;
  /** Starts with choosing, without a click. */
  startsAtOnce?: boolean;
  /** It is over, with a new key or without one. */
  onDone?: () => void;
  className?: string;
}

/**
 * Shows the key; a click, and the next keys pressed are the new one. The program's own keys
 * do nothing meanwhile, or the old key would save a clip instead of being chosen again.
 */
export function KeyField({
  field,
  name,
  hotkeys,
  onChange,
  nameOf,
  startsAtOnce = false,
  onDone,
  className = "set-value",
}: KeyFieldProps) {
  const [choosing, setChoosing] = useState(startsAtOnce);
  const [why, setWhy] = useState<string | null>(null);
  const place = useRef<HTMLInputElement>(null);
  const button = useRef<HTMLButtonElement>(null);
  const { optional } = hotkeyAction(field);
  const key = hotkeys[field]?.trim() || null;

  const stop = (byKey: boolean) => {
    if (!choosing) return;
    setChoosing(false);
    setWhy(null);
    onDone?.();
    // The keyboard goes back to the button, but not when it has gone elsewhere already.
    if (byKey) window.setTimeout(() => button.current?.focus());
  };

  useEffect(() => {
    if (!choosing) return;
    place.current?.focus();
    const suspend = () => void setHotkeysSuspended(true).catch(console.error);
    suspend();
    const again = window.setInterval(suspend, ASK_AGAIN_MS);
    return () => {
      window.clearInterval(again);
      void setHotkeysSuspended(false).catch(console.error);
    };
  }, [choosing]);

  const take = ({ key: pressed, why: whyNot }: KeyAnswer) => {
    setWhy(whyNot);
    if (!pressed) return;
    const change = giveKey(hotkeys, field, pressed);
    if (change.takenBy) {
      setWhy(`${keyCap(pressed)} is the key for "${nameOf(change.takenBy)}", which needs one. Choose another key.`);
      return;
    }
    const other = change.swappedWith;
    const others = other && change.hotkeys[other];
    onChange(
      change.hotkeys,
      other &&
        `"${nameOf(other)}" had ${keyCap(pressed)}. It has ${others ? `${keyCap(others)} now` : "no key now"}.`
    );
    stop(true);
  };

  useKeys(
    (_, e) => {
      const isAlone = !e.ctrlKey && !e.altKey && !e.shiftKey && !e.metaKey;
      if (e.repeat) return true;
      if (e.key === "Escape") stop(true);
      else if (isAlone && (e.key === "Delete" || e.key === "Backspace")) {
        if (optional) {
          onChange({ ...hotkeys, [field]: null }, null);
          stop(true);
        } else setWhy(`"${name}" always needs a key. Press the new one.`);
      } else take(readKeyPress(e));
      return true;
    },
    { modal: true, whileTyping: true, active: choosing }
  );
  // Windows only tells about this key when it is let go.
  const latestTake = useRef(take);
  latestTake.current = take;
  useEffect(() => {
    if (!choosing) return;
    const letGo = (e: KeyboardEvent) => {
      if (e.key === "PrintScreen") latestTake.current(readKeyPress(e));
    };
    window.addEventListener("keyup", letGo);
    return () => window.removeEventListener("keyup", letGo);
  }, [choosing]);

  if (!choosing) {
    return (
      <button
        ref={button}
        type="button"
        className={`${className} set-key`}
        aria-label={`${name}: ${key ? keyCap(key) : "no key"}. Choose a key`}
        onClick={() => setChoosing(true)}
      >
        {key ? keyCap(key) : "Set a key"}
      </button>
    );
  }
  const hint = `${optional && key ? "Delete takes the key away, Esc" : "Esc"} leaves it as it is.`;
  return (
    <span className="set-choosing">
      {/* A field and not a button: Space and Enter would press that. */}
      <input
        ref={place}
        type="text"
        readOnly
        value="Press the keys now"
        aria-label={`Press the new keys for "${name}"`}
        aria-describedby={`why-${field}`}
        onBlur={() => stop(false)}
      />
      <span id={`why-${field}`} role="status" className={why ? "small" : "small dim"}>
        {why ?? hint}
      </span>
    </span>
  );
}
