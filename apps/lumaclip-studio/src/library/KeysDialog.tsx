import { Dialog } from "../kit/Dialog";
import { keyCap } from "../kit/keys";
import { useConfig } from "../state/config";

const KEYS: [keys: string[], what: string][] = [
  [["Arrows"], "From clip to clip"],
  [["Home", "End"], "The newest and the oldest"],
  [["Enter"], "Open"],
  [["Space"], "Play a few seconds"],
  [["Ctrl C"], "Copy for Discord"],
  [["S"], "Star"],
  [["F2"], "Change the name"],
  [["Del"], "Delete"],
  [["X"], "Select"],
  [["Ctrl A"], "Select everything shown"],
  [["Ctrl F", "/"], "Find"],
  [["F5"], "Read the clips again"],
  [["Esc"], "Back out"],
];

/** All keys of the Library. */
export function KeysDialog({ onClose }: { onClose: () => void }) {
  const save = useConfig()?.hotkeys.save_replay;
  const keys = save ? [...KEYS, [[keyCap(save)], "Save a clip, also while you play"] as (typeof KEYS)[number]] : KEYS;
  return (
    <Dialog title="Keys" onClose={onClose} className="lib-keys">
      <dl>
        {keys.map(([caps, what]) => (
          <div key={what}>
            <dt>
              {caps.map((cap) => (
                <kbd key={cap}>{cap}</kbd>
              ))}
            </dt>
            <dd>{what}</dd>
          </div>
        ))}
      </dl>
    </Dialog>
  );
}
