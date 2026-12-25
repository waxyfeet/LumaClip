// What a copy for Discord would look like, asked from the program while the edit changes:
// for what is kept now, for each "Keep last" button, and the ladder of lengths.
import { planLengths } from "../api";
import { config } from "../state/config";
import { createStore } from "../state/store";
import { sentence } from "../state/toasts";
import type { ClipRecord, LengthPlan } from "../types";
import { keepLast, keptMs, shapeOf } from "../utils/edit";
import { climb, type Rung } from "./ladder";
import type { EditSession } from "./session";

/** Seconds of "Keep last"; null is all of it. In the order of the keys 1 to 4. */
export const LAST_CHOICES = [15, 30, 60, null] as const;
export type LastChoice = (typeof LAST_CHOICES)[number];

/** A step that would leave out less than this is no choice. */
const WORTH_SECS = 2;

export const lastChoices = (durationMs: number): LastChoice[] =>
  LAST_CHOICES.filter((secs) => secs === null || secs + WORTH_SECS <= durationMs / 1000);

export interface Plans {
  /** For what is kept now; null until the first answer. */
  now: LengthPlan | null;
  /** In the order of `lastChoices`. */
  last: LengthPlan[];
  ladder: Rung[] | null;
  /** Why it cannot be worked out. */
  failed: string | null;
}

/** While a handle is dragged there is a new length with every movement. */
const NOT_MORE_OFTEN_MS = 80;

export class Planner {
  readonly plans = createStore<Plans>({ now: null, last: [], ladder: null, failed: null });

  private closed = false;
  private asking = false;
  private stale = false;
  private lastAsked = 0;
  /** What the ladder on screen was made for. */
  private ladderFor = "";

  constructor(
    private readonly clip: ClipRecord,
    private readonly session: EditSession
  ) {}

  start(): () => void {
    this.closed = false;
    const stop = [
      this.session.edit.subscribe(() => this.wish()),
      config.subscribe(() => this.wish()),
    ];
    this.wish();
    return () => {
      this.closed = true;
      for (const s of stop) s();
    };
  }

  private readonly wish = () => {
    this.stale = true;
    if (this.asking) return;
    this.asking = true;
    const wait = Math.max(0, this.lastAsked + NOT_MORE_OFTEN_MS - performance.now());
    window.setTimeout(() => void this.ask(), wait);
  };

  private async ask() {
    this.stale = false;
    this.lastAsked = performance.now();
    const { clip, session } = this;
    const edit = session.edit.get();
    const limit = config.get()?.upload.default_discord_limit_mb ?? 20;
    const crop = edit.options.crop ?? null;
    const secsOf = (secs: LastChoice) => keptMs(keepLast(edit, secs, clip.duration_ms)) / 1000;
    const plan = (secs: number[]) => planLengths(clip.id, secs, limit, crop);
    try {
      const secs = [keptMs(edit) / 1000, ...lastChoices(clip.duration_ms).map(secsOf)];
      const [now, ...last] = await plan(secs);
      if (this.closed) return;
      this.put({ now, last, failed: null });
      const { speed } = edit.options;
      const ladderFor = `${limit} ${shapeOf(edit)} ${speed}`;
      if (ladderFor !== this.ladderFor) {
        const longest = Math.max(clip.duration_ms / 1000 / speed, secs[0]);
        const ladder = await climb(async (s) => (await plan([s]))[0], longest);
        if (this.closed) return;
        this.ladderFor = ladderFor;
        this.put({ ladder });
      }
    } catch (e) {
      console.warn(e);
      if (!this.closed) this.put({ failed: sentence(e) });
    } finally {
      this.asking = false;
      if (this.stale && !this.closed) this.wish();
    }
  }

  private put(part: Partial<Plans>) {
    this.plans.set((now) => ({ ...now, ...part }));
  }
}
