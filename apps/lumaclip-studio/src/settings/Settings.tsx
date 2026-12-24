import { Dialog } from "../kit/Dialog";
import { closeSettings, type SettingsPart } from "../state/view";

/** Stand-in: one column of settings with search, and Save. */
export function Settings({ part, row }: { part: SettingsPart | null; row: string | null }) {
  return (
    <Dialog title="Settings" onClose={closeSettings}>
      <p style={{ padding: 24 }}>
        {part} {row}
      </p>
    </Dialog>
  );
}
