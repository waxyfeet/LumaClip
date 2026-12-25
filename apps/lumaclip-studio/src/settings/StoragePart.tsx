import { useEffect, useState } from "react";
import { getStorageOutlook, openClipsFolder, pickFolder } from "../api";
import { config } from "../state/config";
import type { StorageOutlook } from "../types";
import { roughSize } from "../utils/recording";
import { PathField, pathProblem } from "./controls";
import { EarlierRow, LostRow, WaitingRow } from "./BackAgain";
import { useForm } from "./form";
import { OwnNumber } from "./OwnNumber";
import { Part, Row } from "./Row";
import { clipsRoot, limitText } from "./words";

const NO_LIMIT = 0;
const MAX_LIMIT_GB = 2000;

/** Long enough for a number that is being typed to be finished. */
const TYPING_MS = 250;

/**
 * What a limit would mean on the drive of this clips folder; null while that is being
 * worked out. A folder that cannot be right yet: on the drive of the one that is saved.
 */
export function useOutlook(capGb: number, clipsDir: string): StorageOutlook | null {
  const folder = pathProblem(clipsDir, false) ? null : clipsDir;
  const [outlook, setOutlook] = useState<StorageOutlook | null>(null);
  useEffect(() => {
    let gone = false;
    const timer = window.setTimeout(
      () =>
        void getStorageOutlook(capGb, folder)
          .then((now) => !gone && setOutlook(now))
          .catch(console.error),
      // The first answer is not waited for.
      TYPING_MS
    );
    return () => {
      gone = true;
      window.clearTimeout(timer);
    };
  }, [capGb, folder]);
  return outlook;
}

export function StoragePart() {
  const { draft, change } = useForm();
  const limit = draft.buffer.max_unstarred_storage_gb;
  const outlook = useOutlook(limit, draft.buffer.clips_dir);

  return (
    <Part id="storage">
      <FolderRow outlook={outlook} />
      <Row
        id="limit"
        note={outlook ? limitText(outlook) : undefined}
      >
        <OwnNumber
          label="Use at most"
          value={limit}
          onChange={(gb) => change((d) => (d.buffer.max_unstarred_storage_gb = gb))}
          options={[
            ...[25, 50, 100, 200, 500].map((gb) => ({ value: gb, name: `${gb} GB` })),
            { value: NO_LIMIT, name: "No limit", note: "Until the drive is full" },
          ]}
          another={{ name: "Another size", min: 1, max: MAX_LIMIT_GB, unit: "GB" }}
          format={(gb) => `${gb.toLocaleString("en")} GB`}
        />
      </Row>
      <WaitingRow />
      <LostRow />
      <EarlierRow />
    </Part>
  );
}

function FolderRow({ outlook }: { outlook: StorageOutlook | null }) {
  const { draft, change } = useForm();
  const folder = draft.buffer.clips_dir;
  const now = config.get()?.buffer.clips_dir ?? folder;
  const root = clipsRoot(folder);
  const problem = pathProblem(folder, false);
  const isOther = !problem && root.toLowerCase() !== clipsRoot(now).toLowerCase();
  const said = [
    !problem && root.toLowerCase() !== folder.trim().replace(/[\\/]+$/, "").toLowerCase() && `Clips go to ${root}`,
    isOther
      ? "The clips you have stay where they are"
      : outlook?.drive_free_bytes != null && `${roughSize(outlook.drive_free_bytes)} free`,
  ].filter(Boolean);
  return (
    <Row id="clips-folder" note={said.join(". ")} warning={problem}>
      <PathField
        label="Clips folder"
        value={folder}
        onChange={(path) => change((d) => (d.buffer.clips_dir = path))}
        pick={() => pickFolder("Choose the folder for your clips")}
        open={problem || isOther ? undefined : openClipsFolder}
      />
    </Row>
  );
}
