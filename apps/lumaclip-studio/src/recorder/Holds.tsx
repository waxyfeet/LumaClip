// What a save would hold if the key was pressed now.
import { Icon } from "../kit/icons";
import { keyCap } from "../kit/keys";
import { useConfig } from "../state/config";
import { pause, saveNow } from "../state/recorder";
import type { RecorderHealth, RecorderReport, SoundLane } from "../types";
import { clock } from "../utils/format";
import { laneName } from "../utils/sound";
import { Proof } from "./Proof";
import { loudness } from "./words";

interface HoldsProps {
  health: RecorderHealth;
  /** Null: not known yet. */
  report: RecorderReport | null;
  /** By hand, until it is told to go on. */
  paused: boolean;
}

export function Holds({ health, report, paused }: HoldsProps) {
  const key = useConfig()?.hotkeys.save_replay;
  const { lamp, ready_secs, target_secs } = health;
  const closed = lamp === "closed";
  // How loud it is now says nothing about what was recorded before.
  const lanes = closed || lamp === "hidden" ? [] : (report?.lanes ?? []);
  const ready = clock(ready_secs * 1000);
  const full = ready_secs >= target_secs;
  return (
    <section>
      <h3>{key ? <>If you press <kbd>{keyCap(key)}</kbd> now, you get this:</> : "If you save now, you get this:"}</h3>
      <div className="rec-picture">
        <span className="soft">Picture</span>
        <div className="rec-bar" role="img" aria-label={`${ready} of ${clock(target_secs * 1000)}`}>
          <i style={{ width: `${target_secs > 0 ? Math.min(100, (ready_secs / target_secs) * 100) : 0}%` }} />
        </div>
        <span className="num">{full || closed ? ready : `${ready} of ${clock(target_secs * 1000)}`}</span>
      </div>
      <div className="rec-holds">
        <div>
          {closed ? (
            <>
              <p className="soft">It stays for half an hour, or until the next game starts.</p>
              <button type="button" className="btn main" onClick={() => void saveNow()}>
                Save last {ready}
                {key && <kbd>{keyCap(key)}</kbd>}
              </button>
            </>
          ) : paused ? (
            <>
              <p className="soft">Nothing is added to it until you start again.</p>
              <button type="button" className="btn main" onClick={() => void pause(false)}>
                Record again
              </button>
            </>
          ) : lamp === "hidden" ? (
            <p className="soft">Recording goes on by itself as soon as that is off the screen.</p>
          ) : (
            <ul className="rec-lanes">
              {lanes.map((lane) => (
                <Lane key={lane.name} lane={lane} />
              ))}
            </ul>
          )}
        </div>
        <Proof readySecs={ready_secs} main={!paused && !closed} />
      </div>
    </section>
  );
}

function Lane({ lane }: { lane: SoundLane }) {
  const loud = lane.recording ? loudness(lane.peak_db) : 0;
  return (
    <li>
      <span className="soft">{laneName(lane.name)}</span>
      <span className="cut" title={lane.source ?? undefined}>
        {lane.source}
      </span>
      {lane.recording ? (
        <span className="rec-level" title={loud > 0 ? "How loud it is now" : "Quiet now"}>
          <i style={{ width: `${loud * 100}%` }} />
          <span className="unseen">{loud > 0 ? "recorded, heard now" : "recorded, quiet now"}</span>
        </span>
      ) : (
        <b className="rec-not">
          <Icon name="muted" size={16} /> Not recorded
        </b>
      )}
    </li>
  );
}
