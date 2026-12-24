// "Look on normal screens": how an HDR clip looks once it goes out in normal colours.
// Three small pictures of its moment to choose from, and three sliders for the rest.
import { useEffect, useState } from "react";
import { isInFront } from "../../state/start";
import { isRecording, useHealth } from "../../state/recorder";
import { useStore } from "../../state/store";
import type { ToneMapParams } from "../../types";
import { momentOf } from "../../utils/clips";
import { sameTone } from "../../utils/edit";
import { looksFrom, TONE_RANGE } from "../looks";
import { useOpen } from "../open";
import { friendStill } from "../stills";

export function Looks() {
  const { session, friends, natural } = useOpen();
  const tone = useStore(session.edit, (e) => e.tone);
  const pictures = useLookPictures();
  const looks = looksFrom(natural);
  const own = !looks.some((l) => sameTone(l.tone, tone));
  const [adjusting, setAdjusting] = useState(own);
  const change = (next: ToneMapParams, kind = "") => {
    session.change({ ...session.now, tone: next }, kind);
    // It cannot be judged on the HDR original.
    friends.set(true);
  };
  return (
    <section className="ed-looks" aria-label="Look on normal screens">
      <div className="row">
        <h3 className="grow">Look on normal screens</h3>
        <button type="button" className="btn plain" aria-expanded={adjusting} onClick={() => setAdjusting(!adjusting)}>
          Adjust
        </button>
      </div>
      <div className={pictures ? "ed-looklist" : "ed-looklist names"} role="group" aria-label="Look">
        {looks.map((look, i) => (
          <button key={look.name} type="button" aria-pressed={sameTone(look.tone, tone)} onClick={() => change(look.tone)}>
            {pictures && <span>{pictures[i] && <img src={pictures[i]} alt="" draggable={false} />}</span>}
            {look.name}
          </button>
        ))}
      </div>
      {adjusting && (
        <div className="ed-sliders">
          <ToneSlider name="Brightness" part="exposure" tone={tone} onChange={change} />
          <ToneSlider name="Colour" part="saturation" tone={tone} onChange={change} />
          <ToneSlider name="Contrast" part="contrast" tone={tone} onChange={change} />
        </div>
      )}
    </section>
  );
}

const STEP = 5;

interface ToneSliderProps {
  name: string;
  part: keyof typeof TONE_RANGE;
  tone: ToneMapParams;
  onChange: (tone: ToneMapParams, kind: string) => void;
}

/** In percent of what the program does by itself. */
function ToneSlider({ name, part, tone, onChange }: ToneSliderProps) {
  const usual = useOpen().natural[part] || 1;
  const percent = Math.round((tone[part] / usual) * 100);
  const { from, to } = TONE_RANGE[part];
  return (
    <label className="ed-slider">
      <span>{name}</span>
      <output className="num">{percent} %</output>
      <input
        type="range"
        min={Math.ceil((from / usual) * (100 / STEP)) * STEP}
        max={Math.floor((to / usual) * (100 / STEP)) * STEP}
        step={STEP}
        value={percent}
        aria-valuetext={`${percent} %`}
        onChange={(e) => onChange({ ...tone, [part]: (Number(e.target.value) / 100) * usual }, `tone ${part}`)}
      />
    </label>
  );
}

/** The pictures of the clip that is open; the next clip takes their place. */
let made: { clipId: string; urls: (string | null)[] } | null = null;

function keepPicture(clipId: string, i: number, url: string) {
  if (made?.clipId !== clipId) {
    made?.urls.forEach((old) => old && URL.revokeObjectURL(old));
    made = { clipId, urls: [null, null, null] };
  }
  made.urls = made.urls.map((old, at) => (at === i ? url : old));
}

/**
 * The clip's moment in the three looks, made one after the other. Null while there are only
 * names: making them takes the graphics card, which belongs to a game that is recorded.
 */
function useLookPictures(): (string | null)[] | null {
  const { clip, natural } = useOpen();
  const busy = isRecording(useHealth());
  const [front, setFront] = useState(isInFront);
  const [urls, setUrls] = useState(() => (made?.clipId === clip.id ? made.urls : null));
  const complete = urls?.every(Boolean) ?? false;
  useEffect(() => {
    const look = () => setFront(isInFront());
    window.addEventListener("focus", look);
    window.addEventListener("blur", look);
    return () => {
      window.removeEventListener("focus", look);
      window.removeEventListener("blur", look);
    };
  }, []);
  useEffect(() => {
    if (busy || !front || complete) return;
    const stop = new AbortController();
    const make = async () => {
      for (const [i, look] of looksFrom(natural).entries()) {
        if (made?.clipId === clip.id && made.urls[i]) continue;
        const url = await friendStill(clip.id, momentOf(clip), look.tone, stop.signal);
        keepPicture(clip.id, i, url);
        setUrls(made?.urls ?? null);
      }
    };
    make().catch((e) => {
      if (!stop.signal.aborted) console.warn(e);
    });
    return () => stop.abort();
  }, [clip, natural, busy, front, complete]);
  // Room for them is made at once, so that nothing moves when they arrive.
  return urls ?? (busy ? null : NONE);
}

const NONE = [null, null, null];
