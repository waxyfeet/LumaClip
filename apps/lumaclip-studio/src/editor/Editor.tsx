import { Icon } from "../kit/icons";
import { JobsButton, LampButton, SaveButton } from "../kit/TopBar";
import { openLibrary } from "../state/view";

/** Stand-in: one clip, cut and sent. */
export function Editor({ clipId }: { clipId: string }) {
  return (
    <div className="app">
      <header className="top">
        <button type="button" className="btn" onClick={openLibrary}>
          <Icon name="back" />
          Library
        </button>
        <span className="soft">{clipId}</span>
        <div className="grow" />
        <JobsButton />
        <LampButton />
        <SaveButton />
      </header>
    </div>
  );
}
