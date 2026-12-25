// The picture: the clip's still at once, the film over it as soon as it is there, and for
// an HDR clip either the original or what friends see on a normal screen.
import { useCallback, useEffect, useRef, useState } from "react";
import { useLaneSound, useRestingFilm } from "../kit/film";
import { useKeys } from "../kit/keys";
import { pictureOf, useLibrary } from "../state/library";
import { useStore } from "../state/store";
import { CropFrame } from "./CropFrame";
import { useFilm } from "./film";
import { FriendsLook, SeenSwitch } from "./Friends";
import { NOTHING, type Material } from "./material";
import { useClip, useOpen } from "./open";

interface PictureProps {
  material: Material;
  /** The recording is being replaced: Windows would refuse that while a film reads it. */
  letGo: boolean;
}

export function Picture({ material: prepared, letGo }: PictureProps) {
  const material = letGo ? NOTHING : prepared;
  const { clip, player, session } = useOpen();
  const [film, setFilm] = useState<HTMLVideoElement | null>(null);
  const held = useRef<HTMLCanvasElement>(null);
  const shown = useStore(player.shown);
  const tracks = useStore(session.edit, (e) => e.tracks);
  const quiet = useStore(player.quiet);

  useEffect(() => (film ? player.attach(film) : undefined), [film, player]);
  // While one film takes the place of another, the last picture stays where it is.
  const hold = useCallback(() => {
    if (!film || !held.current || !player.shown.get()) return;
    held.current.width = film.clientWidth;
    held.current.height = film.clientHeight;
    held.current.getContext("2d")?.drawImage(film, 0, 0, film.clientWidth, film.clientHeight);
  }, [film, player]);
  const state = useFilm(film, material, hold);
  useRestingFilm(film);
  useLaneSound(film, material.lanes, quiet ? QUIET : tracks);
  useEffect(() => {
    // Without tracks of its own the film is heard itself.
    if (film && !material.lanes) film.muted = quiet;
  }, [film, material.lanes, quiet]);

  useKeys((key, event) => {
    if (!["Space", "M", "L"].includes(key)) return false;
    // Held down it is still one press.
    if (event.repeat) return true;
    if (key === "Space") player.toggle();
    else if (key === "M") player.quiet.set(!player.quiet.get());
    else player.loop.set(!player.loop.get());
    return true;
  });

  return (
    <div className="ed-stage">
      <div
        className="ed-pic"
        style={{ "--ratio": clip.width / clip.height } as React.CSSProperties}
        onClick={() => player.toggle()}
      >
        <Still />
        <canvas ref={held} className="ed-held" aria-hidden="true" />
        <video
          ref={setFilm}
          className="ed-film"
          style={{ opacity: shown ? 1 : 0, filter: state.filtered ? "url(#ed-look)" : undefined }}
          crossOrigin="anonymous"
          preload="auto"
          playsInline
          disablePictureInPicture
          aria-hidden="true"
        />
        {clip.is_hdr && <FriendsLook state={state} />}
        <CropFrame />
        {clip.is_hdr && <SeenSwitch />}
        {state.trouble ? (
          <p className="ed-pill ed-trouble" role="status">
            {state.trouble}
          </p>
        ) : (
          !shown && !letGo && <Opening />
        )}
        <Hint />
      </div>
    </div>
  );
}

/** Every track silent, for this ear only. */
const QUIET = Array.from({ length: 16 }, (_, track_index) => ({ track_index, muted: true, gain: 1 }));

function Still() {
  const clip = useClip();
  // Its address changes when the picture is made again.
  useLibrary((l) => l.pictures[clip.id]);
  const url = pictureOf(clip);
  const [gone, setGone] = useState<string | null>(null);
  if (!url || gone === url) return null;
  return <img className="ed-still" src={url} alt="" onError={() => setGone(url)} />;
}

const LONG_MS = 800;

/** Said only when it takes a while: most films are there at once. */
function Opening() {
  const [long, setLong] = useState(false);
  useEffect(() => {
    const timer = window.setTimeout(() => setLong(true), LONG_MS);
    return () => window.clearTimeout(timer);
  }, []);
  return (
    long && (
      <p className="ed-pill ed-trouble" role="status">
        Opening the film
      </p>
    )
  );
}

/** What to do next while a piece is being marked. */
function Hint() {
  const { session } = useOpen();
  const marked = useStore(session.marked);
  return (
    <p className="ed-pill ed-hint" role="status" hidden={!marked}>
      {marked &&
        (marked.to === null ? "Press X again where it ends. Esc stops." : "X cuts this piece out. Esc lets it go.")}
    </p>
  );
}
