// The three lanes of the strip: light, film and sound, one below the other with the same
// time at the same place. They are drawn again when another part is shown, not while
// something is dragged.
import { memo, useMemo } from "react";
import type { ClipEdit, ClipRecord, PreparedAudioLane, StripPicture } from "../types";
import { whiteHeight } from "../utils/light";
import { lightBlocks, picturesFor, placeIn, soundBars, type StripView } from "./stripView";

const percent = (share: number) => `${share * 100}%`;

interface LightProps {
  clip: ClipRecord;
  view: StripView;
  /** As a normal screen shows it: nothing above white. */
  folded: boolean;
}

export const LightLane = memo(function LightLane({ clip, view, folded }: LightProps) {
  const blocks = useMemo(() => lightBlocks(clip, view), [clip, view]);
  const white = whiteHeight(clip);
  return (
    <div className={folded ? "ed-light folded" : "ed-light"} aria-hidden="true">
      {blocks.map((b) => {
        const left = Math.max(0, placeIn(view, b.from));
        const right = Math.min(1, placeIn(view, b.to));
        return (
          <span key={b.from} style={{ left: percent(left), width: percent(right - left) }}>
            <i style={{ height: percent(b.grey) }} />
            {b.amber > 0 && <b style={{ height: percent(b.amber), bottom: percent(b.grey) }} />}
          </span>
        );
      })}
      <em style={{ bottom: percent(white) }}>
        <span>white on a normal screen</span>
      </em>
    </div>
  );
});

/** A film lane is this high; how wide its pictures are follows from the clip. */
const FILM_PX = 66;

interface FilmProps {
  clip: ClipRecord;
  view: StripView;
  pictures: StripPicture[];
  /** Of the strip, in pixels. */
  width: number;
}

export const FilmLane = memo(function FilmLane({ clip, view, pictures, width }: FilmProps) {
  // An upright recording has narrow pictures: not more than are worth looking at.
  const each = Math.max(60, FILM_PX * (clip.width / clip.height));
  const count = Math.max(1, Math.round(width / each));
  return (
    <div className="ed-filmlane" aria-hidden="true">
      {picturesFor(view, count, pictures).map((url, i) => (
        <i key={i}>{url && <img src={url} alt="" draggable={false} />}</i>
      ))}
    </div>
  );
});

const BAR_PX = 4;

interface SoundProps {
  clip: ClipRecord;
  view: StripView;
  lanes: PreparedAudioLane[] | null;
  tracks: ClipEdit["tracks"];
  width: number;
}

export const SoundLane = memo(function SoundLane({ clip, view, lanes, tracks, width }: SoundProps) {
  const count = Math.max(1, Math.floor(width / BAR_PX));
  const path = useMemo(
    () =>
      soundBars(lanes ?? [], tracks, clip.duration_ms, view, count)
        .map((v, i) => `M${i + 0.35} 1V${(1 - Math.max(0.05, v * 0.92)).toFixed(3)}`)
        .join(""),
    [clip, view, lanes, tracks, count]
  );
  return (
    <div className="ed-soundlane" aria-hidden="true">
      {lanes && (
        <svg viewBox={`0 0 ${count} 1`} preserveAspectRatio="none">
          <path d={path} />
        </svg>
      )}
    </div>
  );
});
