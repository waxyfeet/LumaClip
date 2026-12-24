import { useEffect, useState } from "react";
import { getStorageOutlook, openClipsFolder, pickFolder } from "../api";
import { config } from "../state/config";
import type { StorageOutlook } from "../types";
import { about, count } from "../utils/format";
import { roughSize } from "../utils/recording";
import { PathField, pathProblem } from "./controls";
import { EarlierRow, LostRow, WaitingRow } from "./BackAgain";
import { useForm } from "./form";
import { OwnNumber } from "./OwnNumber";
import { Part, Row } from "./Row";
import { clipsRoot } from "./words";

const NO_LIMIT = 0;
const MAX_LIMIT_GB = 2000;

/** Long enough for a number that is being typed to be finished. */
const TYPING_MS = 250;

/**
 * What a limit would mean; null while that is being worked out. Asked again when `folder`,
 * the saved one, is another: the free space is that of its drive.
 */
export function useOutlook(capGb: number, folder = ""): StorageOutlook | null {
  const [outlook, setOutlook] = useState<StorageOutlook | null>(null);
  useEffect(() => {
    let gone = false;
    const timer = window.setTimeout(
      () =>
        void getStorageOutlook(capGb)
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

/** "38 GB used, room for about 40 more", or what a lower limit costs. */
export function limitText(outlook: StorageOutlook): string {
  const used = `${roughSize(outlook.used_bytes)} used${
    outlook.starred_bytes > 0 ? `, and ${roughSize(outlook.starred_bytes)} by starred clips, which never go and do not count` : ""
  }`;
  if (outlook.cap_bytes === 0) return `${used}. Nothing is deleted by itself`;
  if (outlook.over_count > 0) {
    return `${count(outlook.over_count, "clip")} (${roughSize(outlook.over_bytes)}) would go to the Recycle Bin with the next clip you save. ${roughSize(outlook.used_bytes)} used now`;
  }
  if (outlook.room_for === null) return used;
  return outlook.room_for > 0
    ? `${roughSize(outlook.used_bytes)} used, room for about ${about(outlook.room_for).toLocaleString("en")} more. Then the oldest without a star goes`
    : `${used}. The oldest clip without a star goes with the next one`;
}

export function StoragePart() {
  const { draft, change } = useForm();
  const limit = draft.buffer.max_unstarred_storage_gb;
  const outlook = useOutlook(limit);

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
