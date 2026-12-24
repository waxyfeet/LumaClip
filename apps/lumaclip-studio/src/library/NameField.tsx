import { useEffect, useRef } from "react";
import { useKeys } from "../kit/keys";
import type { ClipRecord } from "../types";
import { ownName } from "../utils/clips";

interface NameFieldProps {
  clip: ClipRecord;
  /** The text, or null when the name stays; `byKey`: the keyboard was still in here. */
  onDone: (text: string | null, byKey: boolean) => void;
}

/** Changes a name in place. */
export function NameField({ clip, onDone }: NameFieldProps) {
  const field = useRef<HTMLInputElement>(null);
  const before = ownName(clip) ?? "";
  // Leaving the field ends it too, and it is left by ending it.
  const over = useRef(false);
  const done = (keep: boolean, byKey: boolean) => {
    if (over.current) return;
    over.current = true;
    const text = field.current?.value.trim() ?? "";
    onDone(keep && text !== before ? text : null, byKey);
  };
  useEffect(() => {
    field.current?.select();
  }, []);
  useKeys(
    (key) => {
      if (key !== "Enter" && key !== "Escape") return false;
      done(key === "Enter", true);
      return true;
    },
    { whileTyping: true }
  );
  return (
    <input
      ref={field}
      autoFocus
      defaultValue={before}
      placeholder="Name this clip"
      aria-label="Name of the clip"
      maxLength={200}
      onBlur={() => done(true, false)}
    />
  );
}
