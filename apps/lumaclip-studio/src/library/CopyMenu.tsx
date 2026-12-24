import { useEffect, useMemo, useState, type RefObject } from "react";
import { planLengths } from "../api";
import { DiscordLimit, OldLimitHint, useDiscordLimit } from "../kit/DiscordLimit";
import { Menu } from "../kit/Popover";
import type { ClipRecord, JobRequest, LengthPlan } from "../types";
import { editOf, keptMs } from "../utils/edit";
import { clock } from "../utils/format";
import { lengthChoices, planPicture, planResult } from "../utils/lengths";
import { AT_ONCE, copyRequest } from "./actions";

const STEPS_SECS = [15, 30];

interface Choice {
  label: string;
  /** For the request; null: the kept edit, or all of a clip that has none. */
  secs: number | null;
}

function choicesFor(clips: readonly ClipRecord[]): Choice[] {
  if (clips.length > 1) {
    const longest = Math.max(...clips.map((c) => c.duration_ms));
    return lengthChoices(longest, STEPS_SECS).map((c) =>
      c.all ? { label: "All of each", secs: null } : { label: `${c.label} of each`, secs: c.secs }
    );
  }
  const [clip] = clips;
  const edit = editOf(clip);
  const parts = lengthChoices(clip.duration_ms, STEPS_SECS).map((c) => ({
    label: c.label,
    // As long as the clip: the whole recording, although an edit is kept with it.
    secs: c.all && !edit ? null : Math.ceil(c.secs),
  }));
  return edit ? [{ label: `Your edit, ${clock(keptMs(edit))}`, secs: null }, ...parts] : parts;
}

/** What one choice makes of one clip. */
async function planFor(clip: ClipRecord, secs: number | null, limit: number): Promise<LengthPlan> {
  const edit = secs === null ? editOf(clip) : null;
  const whole = clip.duration_ms / 1000;
  const length = edit ? keptMs(edit) / 1000 : Math.min(secs ?? whole, whole);
  return (await planLengths(clip.id, [length], limit, edit?.options.crop ?? null))[0];
}

const rank = (p: LengthPlan) => (p.fits ? Math.min(p.width, p.height) * 1000 + p.fps - (p.soft ? 500 : 0) : -1);

/** The result in words. For several clips the least of them counts. */
function resultText(plans: readonly LengthPlan[]): string {
  const least = plans.reduce((a, b) => (rank(b) < rank(a) ? b : a));
  const long = plans.filter((p) => !p.fits).length;
  if (plans.length === 1 || long === plans.length) return planResult(least);
  if (long > 0) return `${long} of them too long`;
  return plans.every((p) => rank(p) === rank(least)) ? planResult(least) : `${planPicture(least)} or better`;
}

interface CopyMenuProps {
  clips: readonly ClipRecord[];
  /** So many of the selected ones show the same moment as another, and stay here. */
  skipped?: number;
  anchor: RefObject<HTMLElement | null>;
  at?: { x: number; y: number };
  align?: "left" | "right";
  onClose: () => void;
  onChoose: (request: JobRequest) => void;
}

/** How much to send, and what each choice looks like in Discord. */
export function CopyMenu({ clips, skipped = 0, anchor, at, align, onClose, onChoose }: CopyMenuProps) {
  const limit = useDiscordLimit();
  const choices = useMemo(() => choicesFor(clips), [clips]);
  const tooMany = clips.length > AT_ONCE;
  // Null until they are there: the choices can be used before that.
  const [plans, setPlans] = useState<LengthPlan[][] | null>(null);

  useEffect(() => {
    if (tooMany) return;
    let closed = false;
    Promise.all(choices.map((c) => Promise.all(clips.map((clip) => planFor(clip, c.secs, limit)))))
      .then((now) => !closed && setPlans(now))
      .catch(console.error);
    return () => {
      closed = true;
    };
  }, [clips, choices, limit, tooMany]);

  return (
    <Menu
      anchor={anchor}
      at={at}
      align={align}
      label="Copy for Discord"
      onClose={onClose}
      items={choices.map((c, i) => ({
        label: c.label,
        // The room for the result is there from the start.
        note: plans?.[i] ? resultText(plans[i]) : "\u00a0",
        disabled: tooMany || plans?.[i].some((p) => !p.fits),
        run: () => onChoose(copyRequest(clips, c.secs)),
      }))}
      foot={
        <>
          {tooMany && (
            <p className="lib-many">
              Discord takes {AT_ONCE} files in one message. These are {clips.length}.
            </p>
          )}
          {skipped > 0 && <p>Of several saves of one moment, only the best one is sent.</p>}
          <p>
            Made for <DiscordLimit />
          </p>
          <OldLimitHint />
        </>
      }
    />
  );
}
