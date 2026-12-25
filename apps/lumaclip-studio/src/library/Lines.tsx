import { useMemo, useState, type ReactNode } from "react";
import { openUnsavedRecordingsFolder, retryUnsavedRecordings } from "../api";
import { Dialog } from "../kit/Dialog";
import { Icon, type IconName } from "../kit/icons";
import { readUnsaved, receiptRead, refreshByHand, refreshLibrary, useLibrary } from "../state/library";
import { openSettings } from "../state/view";
import { toast, toastError } from "../state/toasts";
import type { TidyReceipt } from "../types";
import { dateOf, eveningOf, timeOfDay } from "../utils/evenings";
import { count } from "../utils/format";
import { awayLine, clipsDriveLine, summarizeOfflineClips } from "../utils/offline";
import { takeOut } from "./actions";
import { receiptText, sizeText, unsavedText } from "./words";

/** Never more than this at once, the most important first. */
const AT_MOST = 2;

/** What is different from usual, above the evenings. */
export function Lines() {
  const error = useLibrary((l) => l.error);
  const offline = useLibrary((l) => l.offline);
  const clips = useLibrary((l) => l.clips);
  const unsaved = useLibrary((l) => l.unsaved);
  const receipt = useLibrary((l) => l.receipt);
  const away = useMemo(() => summarizeOfflineClips(clips, offline.clips), [clips, offline]);
  const awayText = awayLine(away);

  const lines: ReactNode[] = [];
  if (error) lines.push(<Failed key="failed" reason={error} />);
  if (offline.clips_drive_offline) {
    lines.push(
      <Line key="drive" icon="warning" bad text={clipsDriveLine(offline.clips_drive_offline)}>
        <button type="button" className="link" onClick={() => void refreshByHand()}>
          Look again
        </button>
        <button type="button" className="link" onClick={() => openSettings("storage")}>
          Choose another folder
        </button>
      </Line>
    );
  }
  if (unsaved && unsaved.count > 0) lines.push(<Unsaved key="unsaved" text={unsavedText(unsaved)} />);
  if (receipt) lines.push(<Receipt key="receipt" receipt={receipt} />);
  if (awayText) {
    lines.push(
      <Line key="away" icon="help" text={awayText}>
        <button type="button" className="link" onClick={() => void refreshByHand()}>
          Look again
        </button>
        <button type="button" className="link" onClick={() => void takeOut(away.ids)}>
          Take {away.ids.length === 1 ? "it" : "them"} out
        </button>
      </Line>
    );
  }
  return lines.length > 0 && <div className="lib-lines">{lines.slice(0, AT_MOST)}</div>;
}

function Line({ icon, bad, text, children }: { icon: IconName; bad?: boolean; text: string; children: ReactNode }) {
  return (
    <div className="lib-say" role="status">
      <span className={bad ? "bad" : "soft"}>
        <Icon name={icon} />
      </span>
      <p className="selectable">{text}</p>
      {children}
    </div>
  );
}

function Failed({ reason }: { reason: string }) {
  const reading = useLibrary((l) => l.refreshing);
  return (
    <Line icon="warning" bad text={`Your clips could not be read. ${reason}`}>
      <button type="button" className="link" disabled={reading} onClick={() => void refreshLibrary()}>
        Try again
      </button>
    </Line>
  );
}

/** Recordings that could not be written yet, because the drive was full or away. */
function Unsaved({ text }: { text: string }) {
  const [trying, setTrying] = useState(false);
  const again = async () => {
    setTrying(true);
    try {
      const { saved, failed, last_error } = await retryUnsavedRecordings();
      if (failed > 0) toastError(`${count(failed, "recording")} could not be saved`, last_error ?? "The files are still there.");
      else if (saved > 0) toast(`${count(saved, "recording")} saved.`);
      await Promise.all([readUnsaved(), refreshLibrary()]);
    } catch (e) {
      toastError("Not saved", e);
    } finally {
      setTrying(false);
    }
  };
  return (
    <Line icon="warning" bad text={text}>
      <button type="button" className="link" disabled={trying} onClick={() => void again()}>
        {trying ? "Trying" : "Try again"}
      </button>
      <button
        type="button"
        className="link"
        onClick={() => void openUnsavedRecordingsFolder().catch((e) => toastError("Not shown", e))}
      >
        Show the folder
      </button>
    </Line>
  );
}

/** What the storage rule deleted. It stays until somebody has read it. */
function Receipt({ receipt }: { receipt: TidyReceipt }) {
  const [shown, setShown] = useState(false);
  const { removed } = receipt;
  // What the rule could take is not meant: that goes at the next save.
  const over = useLibrary(({ outlook }) =>
    outlook && outlook.cap_bytes > 0 && outlook.over_count === 0 ? outlook.used_bytes - outlook.cap_bytes : 0
  );
  const now = new Date();
  const forGood = removed.filter((c) => c.for_good).length;
  return (
    <Line icon="bin" text={receiptText(receipt, now)}>
      <button type="button" className="link" onClick={() => setShown(true)}>
        Which ones
      </button>
      <button type="button" className="link" onClick={() => void receiptRead()}>
        Got it
      </button>
      {shown && (
        <Dialog title="Deleted to make room" onClose={() => setShown(false)} className="lib-next">
          <p className="soft">
            {forGood < removed.length && "They are in the Recycle Bin of Windows until it is emptied or full. "}
            {forGood > 0 &&
              `${forGood < removed.length ? "Not those deleted for good: their" : "Their"} drive was nearly full, or has no Recycle Bin. `}
            {over > 0 && `The clips are still ${sizeText(over)} over the limit, but they are too new to go.`}
          </p>
          <ul>
            {removed.map((clip) => {
              const at = new Date(clip.recorded_at);
              return (
                <li key={clip.id}>
                  <span>
                    <span className="cut">{clip.title}</span>
                    <small className="cut dim">
                      {clip.game_name}, {dateOf(eveningOf(at), now)}, {timeOfDay(at)}, {sizeText(clip.file_size_bytes)}
                      {clip.for_good && ", deleted for good"}
                    </small>
                  </span>
                </li>
              );
            })}
          </ul>
        </Dialog>
      )}
    </Line>
  );
}
