import { useEffect, useRef } from "react";
import { useKeys } from "../kit/keys";
import type { ClipRecord } from "../types";
import { ownName } from "../utils/clips";

interface NameFieldProps {
  clip: ClipRecord;
  /** The text, or null when the name stays; `byKey`: the keyboard was still in here. */
  onDone: (text: string | null, byKey: boolean) => void;
}

/**
 * What was typed and is not done, by the clip's id. A card that a new clip moves on is put
 * on the page anew there, and its field with it.
 */
const drafts = new Map<string, string>();

/** Changes a name in place. */
export function NameField({ clip, onDone }: NameFieldProps) {
  const field = useRef<HTMLInputElement>(null);
  const before = ownName(clip) ?? "";
  const draft = drafts.get(clip.id);
  // Leaving the field ends it too, and it is left by ending it.
  const over = useRef(false);
  const done = (keep: boolean, byKey: boolean) => {
    if (over.current) return;
    over.current = true;
    const text = (drafts.get(clip.id) ?? before).trim();
    drafts.delete(clip.id);
    onDone(keep && text !== before ? text : null, byKey);
  };
  useEffect(() => {
    // The next letter replaces the name as it was, but goes on with one that was being typed.
    if (draft === undefined) field.current?.select();
    else field.current?.setSelectionRange(draft.length, draft.length);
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
      defaultValue={draft ?? before}
      placeholder="Name this clip"
      aria-label="Name of the clip"
      maxLength={200}
      onChange={(e) => drafts.set(clip.id, e.target.value)}
      onBlur={() => done(true, false)}
    />
  );
}
