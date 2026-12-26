import { Dialog } from "../kit/Dialog";
import { keyCap } from "../kit/keys";
import { useConfig } from "../state/config";

export type KeyLine = [keys: string[], what: string];

const KEYS: KeyLine[] = [
  [["Arrows"], "From clip to clip"],
  [["Home", "End"], "The newest and the oldest"],
  [["Enter"], "Open"],
  [["Space"], "Play a few seconds"],
  [["Ctrl C"], "Copy for Discord"],
  [["S"], "Star"],
  [["F2"], "Change the name"],
  [["Del"], "Delete"],
  [["Ctrl Z"], "Bring back what was just deleted"],
  [["X"], "Select"],
  [["Ctrl A"], "Select everything shown"],
  [["Ctrl F", "/"], "Find"],
  [["F5"], "Read the clips again"],
  [["Esc"], "Back out"],
];

/** All keys of a screen: of the Library, unless others are given. */
export function KeysDialog({ lines = KEYS, onClose }: { lines?: KeyLine[]; onClose: () => void }) {
  const save = useConfig()?.hotkeys.save_replay;
  const keys = save ? [...lines, [[keyCap(save)], "Save a clip, also while you play"] as KeyLine] : lines;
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
