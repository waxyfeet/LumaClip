import { useRef } from "react";
import { Popover } from "../kit/Popover";
import { useHealth } from "../state/recorder";
import { showRecorder } from "../state/view";

/** Stand-in: what a save would hold right now, and what the recorder is doing. */
export function RecorderPanel() {
  const lamp = useRef(document.getElementById("lamp"));
  const health = useHealth();
  return (
    <Popover anchor={lamp} label="Recorder" onClose={() => showRecorder(false)}>
      <p style={{ padding: 20 }}>{health.title}</p>
    </Popover>
  );
}
