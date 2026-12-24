import { useState } from "react";
import { telemetry } from "../state/recorder";
import { useStore } from "../state/store";
import { clock } from "../utils/format";
import { HOTKEYS, hotkeyAction, keyWarning, sharesKeyWith, type HotkeyField } from "../utils/hotkeys";
import { useForm } from "./form";
import { KeyField } from "./KeyField";
import { Part, Row } from "./Row";
import type { RowId } from "./rows";

const ROW_OF: Record<HotkeyField, RowId> = {
  save_replay: "key-save",
  save_last_30: "key-save-30",
  toggle_manual_record: "key-record",
  drop_marker: "key-mark",
  take_screenshot: "key-picture",
  toggle_replay: "key-replay",
};

/** What the recorder says about keys, as one text: a list would be a new one every second. */
const useSaidAboutKeys = () =>
  useStore(telemetry, (t) =>
    [...(t?.hotkey_warnings ?? []), ...(t?.health.problems ?? []).filter((p) => p.fix === "key_settings").map((p) => p.text)].join("\n")
  ).split("\n");

export function KeysPart() {
  const { draft, saved, change } = useForm();
  const [exchanged, setExchanged] = useState<{ field: HotkeyField; text: string } | null>(null);
  const said = useSaidAboutKeys();
  const nameOf = (field: HotkeyField) =>
    field === "save_replay"
      ? `Save the last ${clock(draft.buffer.replay_duration_secs * 1000)}`
      : hotkeyAction(field).name;

  return (
    <Part id="keys" foot="F keys and the number pad also work while you hold Shift or Ctrl in a game.">
      {HOTKEYS.map(({ field }) => {
        const key = draft.hotkeys[field]?.trim() ?? "";
        const isAsSaved = key.toLowerCase() === (saved.hotkeys[field]?.trim() ?? "").toLowerCase();
        const twin = sharesKeyWith(draft.hotkeys, field);
        return (
          <Row
            key={field}
            id={ROW_OF[field]}
            name={nameOf(field)}
            note={exchanged?.field === field ? exchanged.text : undefined}
            warning={
              twin
                ? `"${nameOf(twin)}" has the same key, so only one of them works`
                : isAsSaved && key
                  ? keyWarning(field, key, said)
                  : undefined
            }
          >
            <KeyField
              field={field}
              name={nameOf(field)}
              hotkeys={draft.hotkeys}
              nameOf={nameOf}
              onChange={(hotkeys, text) => {
                change((d) => (d.hotkeys = hotkeys));
                setExchanged(text ? { field, text } : null);
              }}
            />
          </Row>
        );
      })}
    </Part>
  );
}
