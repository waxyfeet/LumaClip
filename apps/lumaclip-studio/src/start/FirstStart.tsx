import { showStart } from "../state/view";

/** Stand-in: the first start, on one page. */
export function FirstStart() {
  return (
    <div className="app">
      <header className="top">
        <button type="button" className="btn main" onClick={() => showStart(false)}>
          Start playing
        </button>
      </header>
    </div>
  );
}
