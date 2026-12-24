// What one can tell the recorder to do, with the keys that do the same inside a game.
import { ignoreProgram } from "../api";
import { Switch } from "../kit/controls";
import { keyCap } from "../kit/keys";
import { readConfig, useConfig } from "../state/config";
import { ask } from "../state/question";
import {
  isRecording,
  mark,
  offUntilNextGame,
  picture,
  readTelemetry,
  recordOrStop,
  switchReplay,
  telemetry,
} from "../state/recorder";
import { useStore } from "../state/store";
import { toast, toastError } from "../state/toasts";
import type { RecorderHealth } from "../types";
import { clock } from "../utils/format";

interface Act {
  label: string;
  hotkey?: string | null;
  run: () => Promise<void>;
}

export function Acts({ health, paused }: { health: RecorderHealth; paused: boolean }) {
  const keys = useConfig()?.hotkeys;
  const { lamp, recording_secs, game } = health;
  const acts: Act[] = [];
  // Without pictures there is nothing to record, to mark or to take.
  if (isRecording(health)) {
    acts.push(
      {
        label: recording_secs === null ? "Record until I stop" : `Stop recording ${clock(recording_secs * 1000)}`,
        hotkey: keys?.toggle_manual_record,
        run: recordOrStop,
      },
      { label: "Mark this moment", hotkey: keys?.drop_marker, run: mark },
      { label: "Take a picture", hotkey: keys?.take_screenshot, run: picture }
    );
  }
  if (!paused && game !== null && lamp !== "closed" && lamp !== "stopped" && lamp !== "off") {
    acts.push({ label: "Off until the next game", run: offUntilNextGame });
  }
  if (acts.length === 0) return null;
  return (
    <section className="rec-acts">
      {acts.map((act) => (
        // The label of the first one counts the seconds: it stays the same button.
        <button
          key={act.hotkey ?? act.label}
          type="button"
          className="btn"
          onClick={() => void act.run()}
        >
          <span>{act.label}</span>
          {act.hotkey && <kbd>{keyCap(act.hotkey)}</kbd>}
        </button>
      ))}
    </section>
  );
}

/** What changes more than this moment stands below, quietly. */
export function Quietly({ health }: { health: RecorderHealth }) {
  const on = useConfig()?.replay_enabled;
  const exe = useStore(telemetry, (t) => t?.active_game_exe);
  const { game, lamp } = health;
  const never = async () => {
    if (!game || !exe) return;
    const yes = await ask({
      title: `Never record ${game}?`,
      text: `LumaClip ignores ${exe} from now on. Clips you have stay. To take it back: Settings, Privacy.`,
      yes: "Never record it",
    });
    if (!yes) return;
    try {
      await ignoreProgram(exe);
      toast(`${game} is not recorded any more`);
    } catch (e) {
      toastError(`${game} is still recorded`, e);
    }
    void readTelemetry();
    void readConfig().catch(console.error);
  };
  return (
    <section className="rec-quiet">
      {on !== undefined && (
        <>
          <Switch on={on} label="Instant Replay" onChange={(to) => void switchReplay(to)} />
          <span>
            Instant Replay <span className="soft">{on ? "keeps the last minutes of every game" : "is off"}</span>
          </span>
        </>
      )}
      <span className="grow" />
      {game && exe && lamp !== "closed" && (
        <button type="button" className="btn plain" onClick={() => void never()}>
          Never record this game
        </button>
      )}
    </section>
  );
}
