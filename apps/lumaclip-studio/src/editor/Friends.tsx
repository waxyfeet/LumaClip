// "What friends see": an HDR clip as a normal screen shows it. Paused it is the exact
// picture, made by the exporter; playing it is a preview. A line says which of the two.
import { useEffect, useRef, useState } from "react";
import { useKeys } from "../kit/keys";
import { useStore } from "../state/store";
import type { ToneMapParams } from "../types";
import { lightHeight, nitsAt, whiteHeight } from "../utils/light";
import type { FilmState } from "./film";
import { useOpen } from "./open";
import { friendStill } from "./stills";

/** "HDR original | What friends see" */
export function SeenSwitch() {
  const { friends } = useOpen();
  const on = useStore(friends);
  useKeys((key) => {
    if (key !== "H") return false;
    friends.set(!friends.get());
    return true;
  });
  return (
    <div className="ed-see" role="group" aria-label="What the picture shows" onClick={(e) => e.stopPropagation()}>
      <button type="button" aria-pressed={!on} onClick={() => friends.set(false)}>
        HDR original
      </button>
      <button type="button" aria-pressed={on} onClick={() => friends.set(true)}>
        What friends see
      </button>
      <kbd title="H changes between them">H</kbd>
    </div>
  );
}

/** The exact picture over the film, the look laid over the film, and the line about it. */
export function FriendsLook({ state }: { state: FilmState }) {
  const { friends } = useOpen();
  const on = useStore(friends);
  const { filtered } = state;
  return (
    <>
      {filtered && (
        <svg className="unseen" aria-hidden="true">
          <filter id="ed-look" colorInterpolationFilters="sRGB">
            <feColorMatrix type="saturate" values={String(filtered.saturate)} />
            <feComponentTransfer>
              <feFuncR type="linear" slope={filtered.slope} intercept={filtered.lift} />
              <feFuncG type="linear" slope={filtered.slope} intercept={filtered.lift} />
              <feFuncB type="linear" slope={filtered.slope} intercept={filtered.lift} />
            </feComponentTransfer>
          </filter>
        </svg>
      )}
      {on ? <Exact state={state} /> : <Nits />}
    </>
  );
}

/** "up to 900 nits here" */
function Nits() {
  const { clip, player } = useOpen();
  const nits = useStore(player.at, (at) => nitsAt(clip, at));
  if (nits === null) return null;
  return (
    <p className="ed-pill ed-said num">
      up to <b className={lightHeight(nits) > whiteHeight(clip) ? "above" : undefined}>{nits.toLocaleString("en")} nits</b> here
    </p>
  );
}

/** The place has to stay the same for this long before a picture of it is made. */
const STANDS_STILL_MS = 250;

type Exactness = { url: string | null; failed: boolean };
const NONE: Exactness = { url: null, failed: false };

/** The frame that the film stands on, as the exporter makes it; nothing while it plays. */
function useExactPicture(): Exactness {
  const { clip, player, session } = useOpen();
  const [exact, setExact] = useState(NONE);
  useEffect(() => {
    let wanted = "";
    let stop = new AbortController();
    let timer = 0;
    let shown: string | null = null;
    const drop = () => {
      window.clearTimeout(timer);
      stop.abort();
      if (shown) URL.revokeObjectURL(shown);
      shown = null;
      setExact(NONE);
    };
    const look = () => {
      const playing = player.playing.get();
      const at = player.at.get();
      const { tone } = session.edit.get();
      const what = playing ? "" : JSON.stringify([at, tone]);
      if (what === wanted) return;
      wanted = what;
      drop();
      if (playing) return;
      stop = new AbortController();
      const { signal } = stop;
      timer = window.setTimeout(() => void make(at, tone, signal), STANDS_STILL_MS);
    };
    const make = async (at: number, tone: ToneMapParams, signal: AbortSignal) => {
      try {
        const last = Math.max(0, clip.duration_ms - Math.ceil(1000 / Math.max(1, clip.fps)));
        const url = await friendStill(clip.id, Math.min(at, last), tone, signal, true);
        // Another frame or another look by now: this one is late.
        if (signal.aborted) return URL.revokeObjectURL(url);
        shown = url;
        setExact({ url, failed: false });
      } catch (e) {
        if (signal.aborted) return;
        console.warn(e);
        setExact({ url: null, failed: true });
      }
    };
    look();
    const hear = [player.at, player.playing, session.edit].map((s) => s.subscribe(look));
    return () => {
      for (const h of hear) h();
      drop();
    };
  }, [clip, player, session]);
  return exact;
}

function Exact({ state }: { state: FilmState }) {
  const { player } = useOpen();
  const { url, failed } = useExactPicture();
  const playing = useStore(player.playing);
  const line = useRef<HTMLParagraphElement>(null);
  const said = url
    ? "The exact picture"
    : playing
      ? state.preview
        ? "A preview while it plays"
        : state.making
          ? "Making the preview. This is still the HDR original"
          : "Only the HDR original can be played here"
      : failed
        ? state.preview
          ? "A preview: the exact picture could not be made"
          : "The exact picture could not be made"
        : "Making the exact picture";
  return (
    <>
      {url && <img className="ed-exact" src={url} alt="" />}
      <p ref={line} className="ed-pill ed-said" role="status">
        {said}
      </p>
    </>
  );
}
