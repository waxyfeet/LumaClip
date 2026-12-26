// The bar at the top: back, what this clip is, and the others of its evening.
import { BackButton, Name, Pager, useEvening } from "../kit/HeadParts";
import { Icon } from "../kit/icons";
import { useKeys } from "../kit/keys";
import { JobsButton, LampButton, SaveButton } from "../kit/TopBar";
import { rename, star, useLibrary } from "../state/library";
import { openClip, openLibrary } from "../state/view";
import { clipNow, useClip, useOpen } from "./open";

export function Head() {
  const { session } = useOpen();
  useKeys((key, e) => {
    if (key !== "Escape") return false;
    if (e.repeat) return true;
    // First what is half done, then the screen.
    if (session.marked.get()) session.marked.set(null);
    else openLibrary();
    return true;
  });
  return (
    <header className="top ed-top">
      <BackButton />
      <ClipName />
      <div className="grow" />
      <Others />
      <JobsButton />
      <LampButton />
      <SaveButton />
    </header>
  );
}

function ClipName() {
  const clip = useClip();
  const turn = () => void star([clip.id], !clip.starred);
  useKeys((key, e) => {
    if (key !== "S") return false;
    // Held down it is still one press.
    if (!e.repeat) turn();
    return true;
  });
  return (
    <Name one={clip} what="clip" rename={(name) => void rename(clipNow(clip), name)}>
      <button
        type="button"
        className={clip.starred ? "ed-star on" : "ed-star"}
        aria-pressed={clip.starred}
        aria-label="Star"
        title={clip.starred ? "Starred: it is never tidied away (S)" : "Star it, so that it is never tidied away (S)"}
        onClick={turn}
      >
        <Icon name="star" size={16} solid={clip.starred} />
      </button>
    </Name>
  );
}

function Others() {
  const { clip } = useOpen();
  const others = useEvening(clip, useLibrary((l) => l.clips));
  return <Pager others={others} what="clip" open={openClip} />;
}
