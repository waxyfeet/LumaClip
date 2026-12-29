// The row under the picture: playing, "Keep last", cutting out, shape, speed, undo.
import { useEffect, useRef, useState } from "react";
import { Icon, type IconName } from "../kit/icons";
import { useKeys } from "../kit/keys";
import { Menu } from "../kit/Popover";
import { library } from "../state/library";
import { useStore } from "../state/store";
import { toast } from "../state/toasts";
import type { AspectPreset, LengthPlan } from "../types";
import { frameOfGame, keepLast, keptLast, keptMs, letGoOfLast, playedMs, shapeOf, withCrop } from "../utils/edit";
import { cropApplies, exportCropSize, ratioOf } from "../utils/exports";
import { fineClock } from "../utils/format";
import { useOpen } from "./open";
import { LAST_CHOICES, lastChoices, type LastChoice } from "./planner";
import { destination } from "./send/destination";
import { viewOf } from "./stripView";

export function Tools() {
  return (
    <div className="ed-tools" role="group" aria-label="Playing and cutting">
      <Play />
      <Time />
      <Loop />
      <Quiet />
      <KeepLast />
      <CutOut />
      <Shape />
      <Speed />
      <span className="grow" />
      <UndoRedo />
    </div>
  );
}

function Play() {
  const { player } = useOpen();
  const playing = useStore(player.playing);
  const name = playing ? "Pause" : "Play";
  return (
    <button type="button" className="ed-play" aria-label={name} title={`${name} (Space)`} onClick={() => player.toggle()}>
      <Icon name={playing ? "pause" : "play"} size={20} />
    </button>
  );
}

/** "0:05.1 / 0:14.2": of what is kept, as it will play. Written without drawing anything else. */
function Time() {
  const { player, session } = useOpen();
  const text = useRef<HTMLSpanElement>(null);
  const total = useStore(session.edit, (e) => fineClock(keptMs(e)));
  useEffect(() => {
    const write = () => {
      if (text.current) text.current.textContent = fineClock(playedMs(session.edit.get(), player.at.get()));
    };
    write();
    const stop = [player.at.subscribe(write), session.edit.subscribe(write)];
    return () => stop.forEach((s) => s());
  }, [player, session]);
  return (
    <div className="ed-time num">
      <span ref={text} /> <span className="dim">/ {total}</span>
    </div>
  );
}

function Loop() {
  const { player } = useOpen();
  const on = useStore(player.loop);
  return (
    <button type="button" className="btn plain square ed-toggle" aria-pressed={on} aria-label="Play it again and again" title="Play it again and again (L)" onClick={() => player.loop.set(!on)}>
      <Icon name="loop" />
    </button>
  );
}

function Quiet() {
  const { player, clip } = useOpen();
  const quiet = useStore(player.quiet);
  if (clip.tracks.length === 0) return null;
  return (
    <button
      type="button"
      className="btn plain square ed-toggle"
      aria-pressed={!quiet}
      aria-label="Sound here"
      title={quiet ? "Silent here. Your friends still hear it (M)" : "Sound here (M)"}
      onClick={() => player.quiet.set(!quiet)}
    >
      <Icon name={quiet ? "muted" : "volume"} />
    </button>
  );
}

const lastName = (secs: LastChoice) => (secs === null ? "All" : secs === 60 ? "1 min" : `${secs} s`);

/** "1080p", "720p 30", "too long": as short as possible. */
const planNote = (plan: LengthPlan): string => {
  if (!plan.fits) return "too long";
  const side = `${Math.min(plan.width, plan.height)}p`;
  return plan.fps < 50 ? `${side} ${plan.fps}` : side;
};

const lastTitle = (secs: LastChoice, chosen: boolean): string => {
  if (secs === null) return "Keep all of it";
  return chosen ? "Back to what was kept before" : `Keep the last ${lastName(secs)}`;
};

function KeepLast() {
  const { clip, session, player, planner, view } = useOpen();
  const kept = useStore(session.edit, (e) => keptLast(e, clip.duration_ms));
  const plans = useStore(planner.plans, (p) => p.last);
  const toDiscord = useStore(destination, (d) => d === "discord");
  const choices = lastChoices(clip.duration_ms);

  /** The length that is chosen already lets go again. */
  const keep = (secs: LastChoice) => {
    const { now } = session;
    const letGo = secs !== null && keptLast(now, clip.duration_ms) === secs;
    session.change(
      letGo
        ? letGoOfLast(now, session.history.get().past, LAST_CHOICES, clip.duration_ms)
        : keepLast(now, secs, clip.duration_ms)
    );
    player.seek(session.now.start_ms);
    if (secs === null) view.set(viewOf(session.now, clip.duration_ms));
  };
  useKeys((key, e) => {
    const at = ["1", "2", "3", "4"].indexOf(key);
    if (at < 0) return false;
    // A length that the clip does not have is all of it.
    if (!e.repeat) keep(choices.includes(LAST_CHOICES[at]) ? LAST_CHOICES[at] : null);
    return true;
  });
  if (choices.length < 2) return null;
  return (
    <div className="ed-keep">
      <span className="soft ed-wide" aria-hidden="true">
        Keep last
      </span>
      <div className="seg" role="group" aria-label="Keep last">
        {choices.map((secs, i) => (
          <button
            key={lastName(secs)}
            type="button"
            aria-pressed={kept === secs}
            title={`${lastTitle(secs, kept === secs)} (${LAST_CHOICES.indexOf(secs) + 1})`}
            onClick={() => keep(secs)}
          >
            {lastName(secs)}
            {toDiscord && <small>{plans[i] ? planNote(plans[i]) : " "}</small>}
          </button>
        ))}
      </div>
    </div>
  );
}

function CutOut() {
  const { session, player } = useOpen();
  const marked = useStore(session.marked);
  const cut = () => {
    const at = player.at.get();
    const wrong = session.cut(at);
    if (wrong) toast(wrong, { key: "cut" });
    // On from behind what is gone now.
    else if (marked) player.seek(Math.max(marked.from, marked.to ?? at));
  };
  useKeys((key, e) => {
    if (key !== "X") return false;
    if (!e.repeat) cut();
    return true;
  });
  return (
    <button
      type="button"
      className={marked ? "btn plain on" : "btn plain"}
      aria-label={marked ? (marked.to === null ? "Cut out up to here" : "Cut this piece out") : "Cut out"}
      title={marked ? "Cut out up to here (X)" : "Cut a piece out: X where it begins, X again where it ends"}
      onClick={cut}
    >
      <Icon name="cut" />
      <span className="ed-wide">Cut out</span>
      <kbd>X</kbd>
    </button>
  );
}

const SHAPES: { aspect: AspectPreset; name: string; icon: IconName }[] = [
  { aspect: "original", name: "Wide", icon: "wide" },
  { aspect: "ratio9x16", name: "Tall", icon: "tall" },
  { aspect: "ratio1x1", name: "Square", icon: "square" },
  { aspect: "ratio16x9", name: "16:9", icon: "wide" },
];

function Shape() {
  const { clip, session } = useOpen();
  const shape = useStore(session.edit, shapeOf);
  const button = useRef<HTMLButtonElement>(null);
  const [open, setOpen] = useState(false);
  // An ultrawide or upright recording can be cut to a normal wide picture, too.
  const offered = SHAPES.filter(
    ({ aspect }) => aspect === "original" || cropApplies(clip.width, clip.height, ratioOf(aspect))
  );
  const own = offered.length > 3 || clip.height > clip.width ? "As recorded" : "Wide";
  const nameOf = (s: (typeof SHAPES)[number]) => (s.aspect === "original" ? own : s.name);
  const now = SHAPES.find((s) => s.aspect === shape) ?? SHAPES[0];
  const take = (aspect: AspectPreset) => {
    if (aspect === shape) return;
    session.change(
      withCrop(session.now, aspect === "original" ? null : frameOfGame(library.get().clips, clip, aspect))
    );
  };
  return (
    <>
      <button
        ref={button}
        type="button"
        className="btn plain"
        aria-haspopup="menu"
        aria-expanded={open}
        aria-label={`Shape: ${nameOf(now)}`}
        title="Shape of the picture"
        onClick={() => setOpen(!open)}
      >
        <Icon name={now.icon} />
        <span className="ed-wide">{nameOf(now)}</span>
      </button>
      {open && (
        <Menu
          anchor={button}
          label="Shape of the picture"
          onClose={() => setOpen(false)}
          items={offered.map((s) => {
            const size = exportCropSize(clip.width, clip.height, ratioOf(s.aspect));
            return {
              label: nameOf(s),
              note: `${s.aspect === "ratio9x16" ? "9:16 for phones, " : s.aspect === "original" ? "As recorded, " : ""}${size.width} x ${size.height}`,
              icon: s.icon,
              checked: s.aspect === shape,
              run: () => take(s.aspect),
            };
          })}
        />
      )}
    </>
  );
}

const SPEEDS = [
  { speed: 0.5, note: "Slow motion" },
  { speed: 1, note: "As recorded" },
  { speed: 2, note: "Twice as fast" },
];

function Speed() {
  const { session } = useOpen();
  const speed = useStore(session.edit, (e) => e.options.speed);
  const button = useRef<HTMLButtonElement>(null);
  const [open, setOpen] = useState(false);
  return (
    <>
      <button
        ref={button}
        type="button"
        className="btn plain"
        aria-haspopup="menu"
        aria-expanded={open}
        aria-label={`Speed: ${speed}x`}
        title="Speed"
        onClick={() => setOpen(!open)}
      >
        <span className="ed-wide">Speed</span>
        <span className="num">{speed}x</span>
      </button>
      {open && (
        <Menu
          anchor={button}
          label="Speed"
          onClose={() => setOpen(false)}
          items={SPEEDS.map((s) => ({
            label: `${s.speed}x`,
            note: s.note,
            checked: s.speed === speed,
            run: () => session.change({ ...session.now, options: { ...session.now.options, speed: s.speed } }),
          }))}
        />
      )}
    </>
  );
}

function UndoRedo() {
  const { session } = useOpen();
  const canUndo = useStore(session.history, (h) => h.past.length > 0);
  const canRedo = useStore(session.history, (h) => h.future.length > 0);
  useKeys((key) => {
    if (key === "Ctrl+Z") session.undo();
    else if (key === "Ctrl+Y" || key === "Ctrl+Shift+Z") session.redo();
    else return false;
    return true;
  });
  return (
    <>
      <button type="button" className="btn plain square" aria-label="Undo" title="Undo (Ctrl+Z)" disabled={!canUndo} onClick={() => session.undo()}>
        <Icon name="undo" />
      </button>
      <button type="button" className="btn plain square" aria-label="Redo" title="Redo (Ctrl+Y)" disabled={!canRedo} onClick={() => session.redo()}>
        <Icon name="redo" />
      </button>
    </>
  );
}
