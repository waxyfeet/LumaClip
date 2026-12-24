// All keys of the editor, behind "?".
import { Dialog } from "../kit/Dialog";

const KEYS: { title: string; keys: [string[], string][] }[] = [
  {
    title: "Playing",
    keys: [
      [["Space"], "Play, pause"],
      [["←", "→"], "One frame; with Shift one second"],
      [["Home", "End"], "First and last picture that is kept"],
      [[",", "."], "Mark before, next mark"],
      [["L"], "Play it again and again"],
      [["M"], "Sound here on or off"],
      [["H"], "HDR original, what friends see"],
    ],
  },
  {
    title: "Cutting",
    keys: [
      [["1", "2", "3", "4"], "Keep the last 15 s, 30 s, 1 min, all"],
      [["I", "O"], "Start here, end here"],
      [["X"], "Cut out: where it begins, then where it ends"],
      [["Shift", "drag"], "Mark a piece in the strip, then X"],
      [["Ctrl Z", "Ctrl Y"], "Undo, redo"],
    ],
  },
  {
    title: "This clip",
    keys: [
      [["Ctrl C"], "Copy for Discord"],
      [["F2"], "Change the name"],
      [["S"], "Star"],
      [["Page Up", "Page Down"], "Clip before, next clip"],
      [["Esc"], "Back to the Library"],
    ],
  },
];

export function KeysHelp({ onClose }: { onClose: () => void }) {
  return (
    <Dialog title="Keys" className="ed-keys" onClose={onClose}>
      <div>
        {KEYS.map(({ title, keys }) => (
          <section key={title}>
            <h3>{title}</h3>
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
          </section>
        ))}
      </div>
    </Dialog>
  );
}
