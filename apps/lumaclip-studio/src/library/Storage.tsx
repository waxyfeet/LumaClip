import { useRef, useState } from "react";
import { Dialog } from "../kit/Dialog";
import { Icon } from "../kit/icons";
import { star, useLibrary } from "../state/library";
import { openSettings } from "../state/view";
import { ownName, playedAt } from "../utils/clips";
import { dateOf, eveningOf } from "../utils/evenings";
import { SmallPicture } from "./SmallPicture";
import { nextIsNear, ruleText, shortName, sizeText, usedText } from "./words";

/** How much room the clips take, what the limit is, and what it does next. */
export function Storage() {
  const outlook = useLibrary((l) => l.outlook);
  const next = useLibrary((l) => l.clips.find((c) => c.id === l.outlook?.next_ids[0]) ?? null);
  const [shown, setShown] = useState(false);
  if (!outlook) return null;
  const { used_bytes, cap_bytes, over_count, next_ids } = outlook;
  const full = cap_bytes > 0 ? Math.min(1, used_bytes / cap_bytes) : null;
  return (
    <section className="lib-room">
      <h2 className="lib-part">
        Clips <span className="num">{usedText(outlook)}</span>
      </h2>
      {full !== null && (
        <div className="meter" role="img" aria-label={`${Math.round(full * 100)} percent of the limit`}>
          <i style={{ width: `${full * 100}%` }} />
        </div>
      )}
      <p>{ruleText(outlook)}</p>
      {next && over_count === 0 && nextIsNear(outlook) && <p>Next: {shortName(next, new Date())}</p>}
      {cap_bytes === 0 ? (
        <button type="button" className="link" onClick={() => openSettings("storage")}>
          Set a limit
        </button>
      ) : (
        next_ids.length > 0 && (
          <button type="button" className="link" onClick={() => setShown(true)}>
            See what goes next
          </button>
        )
      )}
      {shown && <GoesNext onClose={() => setShown(false)} />}
    </section>
  );
}

/** The clips the storage rule takes first. A star keeps one. */
function GoesNext({ onClose }: { onClose: () => void }) {
  const ids = useLibrary((l) => l.outlook?.next_ids) ?? [];
  const clips = useLibrary((l) => l.clips);
  const over = useLibrary((l) => l.outlook?.over_count ?? 0);
  const starred = useLibrary((l) => l.outlook?.starred_bytes ?? 0);
  // One that was kept stays where it is, so that nothing moves under the mouse.
  const listed = useRef<string[]>([]);
  listed.current = [...listed.current, ...ids.filter((id) => !listed.current.includes(id))];
  const rows = listed.current.map((id) => clips.find((c) => c.id === id)).filter((c) => c !== undefined);
  return (
    <Dialog title="What goes next" onClose={onClose} className="lib-next">
      <p className="soft">
        {over > 0
          ? "The first of these go to the Recycle Bin at the next save."
          : "When the limit is reached, these go to the Recycle Bin, the first one first."}{" "}
        Clips with a star stay{starred > 0 && `, and their ${sizeText(starred)} do not count`}.
      </p>
      <ul>
        {rows.map((clip) => (
          <li key={clip.id}>
            <SmallPicture clip={clip} />
            <span>
              <span className="cut">{ownName(clip) ?? clip.game_name}</span>
              <small className="cut dim">
                {[ownName(clip) && clip.game_name, dateOf(eveningOf(playedAt(clip)), new Date()), sizeText(clip.file_size_bytes)]
                  .filter(Boolean)
                  .join(", ")}
              </small>
            </span>
            <button type="button" className="btn" aria-pressed={clip.starred} onClick={() => void star([clip.id], !clip.starred)}>
              <Icon name="star" size={16} solid={clip.starred} />
              {clip.starred ? "Kept" : "Keep"}
            </button>
          </li>
        ))}
      </ul>
      <div className="row end">
        <button
          type="button"
          className="btn"
          onClick={() => {
            onClose();
            openSettings("storage");
          }}
        >
          Change the limit
        </button>
      </div>
    </Dialog>
  );
}
