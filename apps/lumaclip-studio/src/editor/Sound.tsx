// "Your friends hear": one button for each sound track, on or off, with its volume beside
// it. What is not as usual stands on the button.
import { useRef, useState } from "react";
import { Switch } from "../kit/controls";
import { Icon } from "../kit/icons";
import { Popover } from "../kit/Popover";
import { useStore } from "../state/store";
import type { ClipEdit, TrackMixSetting } from "../types";
import { laneName, laneNote, laneTitle } from "../utils/sound";
import { useOpen } from "./open";

const LOUDEST = 2;

export function Sound({ failed }: { failed: boolean }) {
  const { clip, session } = useOpen();
  const tracks = useStore(session.edit, (e) => e.tracks);
  if (clip.tracks.length === 0) {
    return <div className="ed-sound soft">This clip has no sound.</div>;
  }
  const storedName = (track: TrackMixSetting) => clip.tracks.find((t) => t.index === track.track_index)?.name ?? "";
  const sent = tracks.filter((t) => !t.muted).map(storedName);
  return (
    <div className="ed-sound" role="group" aria-label="Your friends hear">
      <span className="ed-wide">Your friends hear</span>
      {tracks.map((track) => (
        <Track key={track.track_index} track={track} stored={storedName(track)} sent={sent} heardHere={!failed} />
      ))}
      <MoreSound />
      {failed && (
        <span className="small soft">All of it is still sent. The tracks cannot be tried here one by one.</span>
      )}
    </div>
  );
}

interface TrackProps {
  track: TrackMixSetting;
  /** Its name as the clip has it. */
  stored: string;
  /** The names of all tracks that are on. */
  sent: readonly string[];
  heardHere: boolean;
}

function Track({ track, stored, sent, heardHere }: TrackProps) {
  const { clip, session } = useOpen();
  const beside = useRef<HTMLButtonElement>(null);
  const [open, setOpen] = useState(false);
  const name = laneName(stored);
  const note = laneNote(stored, clip.game_exe);
  const isVoice = /^mic/i.test(stored.trim());
  const change = (part: Partial<TrackMixSetting>, kind = "") =>
    session.change(
      {
        ...session.now,
        tracks: session.now.tracks.map((t) => (t.track_index === track.track_index ? { ...t, ...part } : t)),
      },
      kind
    );
  const percent = Math.round(track.gain * 100);
  const unusual = [percent !== 100 && `${percent} %`, track.noise_reduction && "cleaned up"].filter(Boolean).join(", ");
  return (
    <div className="ed-track">
      <button
        type="button"
        aria-pressed={!track.muted}
        title={laneTitle(stored, clip.game_exe, !track.muted, sent)}
        onClick={() => change({ muted: !track.muted })}
      >
        <i />
        <span className="cut">{name}</span>
        {unusual && !track.muted && <small>{unusual}</small>}
      </button>
      <button
        ref={beside}
        type="button"
        aria-label={`Volume of ${name}`}
        title="Volume"
        aria-haspopup="dialog"
        aria-expanded={open}
        onClick={() => setOpen(!open)}
      >
        <Icon name="down" size={14} />
      </button>
      {open && (
        <Popover anchor={beside} align="right" className="ed-panel" label={name} onClose={() => setOpen(false)}>
          <label className="ed-slider">
            <span>Volume</span>
            <output className="num">{percent} %</output>
            <input
              type="range"
              min={0}
              max={LOUDEST * 100}
              step={5}
              value={percent}
              aria-valuetext={`${percent} %`}
              onChange={(e) => change({ gain: Number(e.target.value) / 100, muted: false }, `volume ${track.track_index}`)}
            />
          </label>
          {percent !== 100 && (
            <button type="button" className="link small" onClick={() => change({ gain: 1 })}>
              As recorded
            </button>
          )}
          {isVoice && (
            <div className="ed-switchrow">
              <span>
                Clean up noise
                <small>You will hear it in the copy</small>
              </span>
              <Switch label="Clean up noise" on={track.noise_reduction} onChange={(noise_reduction) => change({ noise_reduction })} />
            </div>
          )}
          {note && <p className="small soft">{note}.</p>}
          {!heardHere && <p className="small soft">The volume cannot be tried here. The copy has it.</p>}
        </Popover>
      )}
    </div>
  );
}

/** For all the sound together. */
function MoreSound() {
  const { session } = useOpen();
  const button = useRef<HTMLButtonElement>(null);
  const [open, setOpen] = useState(false);
  const edit = useStore(session.edit);
  const { audio_fade, cut_fade = false } = edit.options;
  const on = [audio_fade, cut_fade, edit.even_loudness].filter(Boolean).length;
  const options = (part: Partial<ClipEdit["options"]>) =>
    session.change({ ...session.now, options: { ...session.now.options, ...part } });
  return (
    <>
      <button ref={button} type="button" className="btn plain" aria-haspopup="dialog" aria-expanded={open} aria-label="More about the sound" onClick={() => setOpen(!open)}>
        More
        {on > 0 && <small className="soft">{on} on</small>}
        <Icon name="down" size={14} />
      </button>
      {open && (
        <Popover anchor={button} className="ed-panel" label="More about the sound" onClose={() => setOpen(false)}>
          <div className="ed-switchrow">
            <span>
              Fade in and out
              <small>The sound, a third of a second at each end</small>
            </span>
            <Switch label="Fade in and out" on={audio_fade} onChange={(audio_fade) => options({ audio_fade })} />
          </div>
          <div className="ed-switchrow">
            <span>
              Soften the cuts
              <small>Picture and sound dip for a moment at each cut</small>
            </span>
            <Switch label="Soften the cuts" on={cut_fade} onChange={(cut_fade) => options({ cut_fade })} />
          </div>
          <div className="ed-switchrow">
            <span>
              Even out the loudness
              <small>Only in what you send, not in clips you keep</small>
            </span>
            <Switch label="Even out the loudness" on={edit.even_loudness} onChange={(even_loudness) => session.change({ ...session.now, even_loudness })} />
          </div>
          <p className="small soft">You will notice these in the copy, not here.</p>
        </Popover>
      )}
    </>
  );
}
