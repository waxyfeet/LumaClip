import { useEffect } from "react";
import { Editor } from "./editor/Editor";
import { QuestionDialog } from "./kit/QuestionDialog";
import { Toasts } from "./kit/Toasts";
import { Library } from "./library/Library";
import { Night } from "./night/Night";
import { RecorderPanel } from "./recorder/RecorderPanel";
import { Settings } from "./settings/Settings";
import { Shot } from "./shot/Shot";
import { FirstStart } from "./start/FirstStart";
import { startWindow } from "./state/start";
import { useView } from "./state/view";

/** One screen at a time, and what lies on top of it. */
export function App() {
  useEffect(startWindow, []);
  const { screen, settings, recorder, start } = useView((v) => v);
  return (
    <>
      {start ? (
        <FirstStart />
      ) : screen.name === "editor" ? (
        <Editor key={screen.clipId} clipId={screen.clipId} />
      ) : screen.name === "night" ? (
        <Night key={screen.evening} evening={screen.evening} />
      ) : screen.name === "shot" ? (
        <Shot key={screen.id} id={screen.id} />
      ) : (
        <Library />
      )}
      {recorder && <RecorderPanel />}
      {settings && <Settings part={settings.part} row={settings.row} />}
      <QuestionDialog />
      <Toasts />
    </>
  );
}
