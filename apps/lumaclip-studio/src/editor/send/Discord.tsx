// What a copy for Discord looks like: the picture, its length and size, and how short it
// has to be for a better one.
import { DiscordLimit, OldLimitHint, useDiscordLimit } from "../../kit/DiscordLimit";
import { useStore } from "../../state/store";
import { toast, toastError } from "../../state/toasts";
import type { LengthPlan } from "../../types";
import { keepTheEnd } from "../../utils/edit";
import { eveningOf, dateOf } from "../../utils/evenings";
import { clock, fineClock, formatBytes } from "../../utils/format";
import { pictureSize, qualityWord } from "../../utils/jobs";
import { betterBy, placeAt, rungAt, rungName, secsOff, type Rung } from "../ladder";
import { useClip, useOpen } from "../open";

export function Discord() {
  const { planner } = useOpen();
  const { now, ladder, failed } = useStore(planner.plans);
  return (
    <div className="ed-result">
      {!now ? (
        <p className="soft">{failed ? `What comes out cannot be worked out: ${failed}` : "Working out what fits"}</p>
      ) : (
        <>
          <p className="ed-big num">
            {now.fits ? pictureSize(now.width, now.height) : "Too long"}
            {now.fits && (
              <small>
                {now.fps} fps, {qualityWord(now)}
              </small>
            )}
          </p>
          <p className="ed-facts">
            <span className="soft">
              <span className="num">{fineClock(now.secs * 1000)}</span>
              {now.fits && `, ${formatBytes(now.estimated_size_bytes)}`}
            </span>
            <DiscordLimit />
          </p>
          {ladder && ladder.length > 1 && <Ladder rungs={ladder} secs={now.secs} />}
          <Advice now={now} ladder={ladder} />
        </>
      )}
      <OldLimitHint />
      <Posted />
    </div>
  );
}

function Ladder({ rungs, secs }: { rungs: Rung[]; secs: number }) {
  const at = rungAt(rungs, secs);
  const said = rungs
    .map((r) => (r.upTo === null ? `${rungName(r.plan)} above that` : `${rungName(r.plan)} up to ${clock(r.upTo * 1000)}`))
    .join(", ");
  return (
    <div className="ed-ladder num" role="img" aria-label={`How long it may be: ${said}`}>
      <ol>
        {rungs.map((r, i) => (
          <li key={i} className={i === at ? "on" : undefined}>
            {i === at && <u style={{ left: `${placeAt(rungs, secs) * 100}%` }} />}
            {rungName(r.plan)}
            {r.upTo !== null && <span>{r.upTo < 90 ? `${Math.floor(r.upTo)} s` : clock(r.upTo * 1000)}</span>}
          </li>
        ))}
      </ol>
    </div>
  );
}

/** Taking off more than half of it is no advice. */
const WORTH_SHARE = 0.5;

function Advice({ now, ladder }: { now: LengthPlan; ladder: Rung[] | null }) {
  const { session, player } = useOpen();
  const limit = useDiscordLimit();
  const { better } = now;
  if (!now.fits) {
    const longest = better ? Math.floor(better.secs) : 0;
    if (longest < 1) return <p className="soft">Make it shorter, or cut a piece out.</p>;
    return (
      <>
        <p className="soft">Up to {clock(longest * 1000)} fits into {limit} MB.</p>
        <button
          type="button"
          className="btn"
          onClick={() => {
            session.change(keepTheEnd(session.now, longest * 1000));
            player.seek(session.now.start_ms);
          }}
        >
          Keep the last {clock(longest * 1000)}
        </button>
      </>
    );
  }
  if (!better) return <p className="soft">This is as sharp as Discord gets.</p>;
  const off = now.secs - better.secs;
  const up = ladder?.[rungAt(ladder, better.secs)]?.plan;
  if (!up || off > now.secs * WORTH_SHARE) return <p className="soft">A shorter piece goes out sharper.</p>;
  return (
    <p className="soft">
      <b>Take {secsOff(off)} s off</b> and it goes out {betterBy(now, up)}.
    </p>
  );
}

/** Where this clip was posted before, with the link to it. */
function Posted() {
  const { uploads } = useClip();
  const last = uploads[uploads.length - 1];
  if (!last || !/^https:/.test(last.url)) return null;
  return (
    <p className="small soft">
      Posted on {dateOf(eveningOf(new Date(last.uploaded_at)), new Date())}.{" "}
      <button
        type="button"
        className="link"
        onClick={() =>
          void navigator.clipboard.writeText(last.url).then(
            () => toast("The link is copied."),
            (e) => toastError("Not copied", e)
          )
        }
      >
        Copy the link
      </button>
    </p>
  );
}
