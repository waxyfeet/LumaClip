import { openLibrary } from "../state/view";

/** Stand-in: "Go through the night", the clips of one evening one after another. */
export function Night({ evening }: { evening: string }) {
  return (
    <div className="app">
      <header className="top">
        <button type="button" className="btn" onClick={openLibrary}>
          Finish {evening}
        </button>
      </header>
    </div>
  );
}
