// The game since it started: how much of it was recorded, what was saved from it, and
// what was left out.
import { useLibrary } from "../state/library";
import type { RecorderReport } from "../types";
import { timeOfDay } from "../utils/evenings";
import { count } from "../utils/format";
import { howLong, leftOut, sinceBar } from "./words";

export function Since({ report, closed }: { report: RecorderReport & { since_ms: number }; closed: boolean }) {
  const clips = useLibrary((l) => l.clips);
  const bar = sinceBar(report, clips, closed ? null : Date.now());
  const out = leftOut(report.gaps);
  const at = (part: number) => `${part * 100}%`;
  return (
    <section>
      <h3>Since the game started at {timeOfDay(new Date(report.since_ms))}</h3>
      <div className="rec-since" aria-hidden="true">
        {bar.gaps.map((g, i) => (
          <span key={i} style={{ left: at(g.from), width: at(g.to - g.from) }} />
        ))}
        {bar.saved.map((s) => (
          <em key={s} style={{ left: at(s) }} />
        ))}
      </div>
      <div className="rec-ends soft">
        <span>
          {howLong(report.recorded_secs)} recorded, {count(report.clips_saved, "clip")} saved
        </span>
        {out && (
          <span className="cut" title={out.all}>
            {out.line}
          </span>
        )}
      </div>
    </section>
  );
}
