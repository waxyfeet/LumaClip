import { JobsButton, LampButton, SaveButton, SettingsButton } from "../kit/TopBar";
import { useLibrary } from "../state/library";
import { openClip } from "../state/view";
import { playedAt } from "../utils/clips";

/** Stand-in: the evenings, the cards and everything around them go here. */
export function Library() {
  const clips = useLibrary((l) => l.clips);
  return (
    <div className="app">
      <header className="top">
        <LampButton />
        <div className="grow" />
        <JobsButton />
        <SaveButton />
        <SettingsButton />
      </header>
      <main style={{ overflow: "auto", padding: 20 }}>
        {clips.map((clip) => (
          <p key={clip.id}>
            <button type="button" className="link" onClick={() => openClip(clip.id)}>
              {clip.title}
            </button>{" "}
            {playedAt(clip).toLocaleString()}
          </p>
        ))}
      </main>
    </div>
  );
}
