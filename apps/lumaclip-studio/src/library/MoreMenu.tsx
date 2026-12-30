import type { RefObject } from "react";
import { Menu, type MenuItem } from "../kit/Popover";
import { refreshByHand } from "../state/library";
import type { ClipRecord, UnreachablePlace } from "../types";
import { formatBytes } from "../utils/format";
import { pictureSize } from "../utils/jobs";
import { askWhatToCopy, copyRecordings, idsOf, open, pickedClips, remove, showFile, shrink, takeOut, toggleStar, toSend } from "./actions";
import { BAR, move, openPile } from "./place";
import { clipsOf, type ClipCell } from "./shelf";
import { sizeText } from "./words";

/** "3840 x 2160, 60 fps, HDR, 114 MB": what the recording itself is. */
export const recordingText = (clip: ClipRecord): string =>
  [pictureSize(clip.width, clip.height), `${clip.fps} fps`, clip.is_hdr && "HDR", formatBytes(clip.file_size_bytes)]
    .filter(Boolean)
    .join(", ");

const starItem = (clips: readonly ClipRecord[]): MenuItem => ({
  label: clips.every((c) => c.starred) ? "Take the star off" : "Star",
  icon: "star",
  keys: "S",
  run: () => toggleStar(clips),
});

interface MoreProps {
  cell: ClipCell;
  /** Its card, for what opens there. */
  card: string;
  away: UnreachablePlace | null;
  anchor: RefObject<HTMLElement | null>;
  at?: { x: number; y: number };
  onClose: () => void;
}

/** Everything a card can do, in a menu: "More" and the right mouse button. */
export function MoreMenu({ cell, card, away, anchor, at, onClose }: MoreProps) {
  const { clip, below } = cell;
  const all = clipsOf(cell);
  const rename: MenuItem = { label: "Rename", keys: "F2", run: () => move({ naming: card }) };
  const items: (MenuItem | null)[] = away
    ? [
        { label: "Look again", note: "When the drive or folder is back", icon: "refresh", keys: "F5", run: () => void refreshByHand() },
        null,
        rename,
        starItem([clip]),
        null,
        { label: "Take it out of the Library", note: "The file stays", icon: "close", run: () => void takeOut(all.map((c) => c.id)) },
      ]
    : [
        below.length > 0
          ? { label: `Open the ${all.length} saves`, icon: "film", keys: "Enter", run: () => openPile(cell) }
          : { label: "Open", icon: "film", keys: "Enter", run: () => open(clip) },
        { label: "Copy for Discord", icon: "copy", keys: "Ctrl C", run: () => askWhatToCopy([clip], { key: card, at }) },
        null,
        rename,
        starItem([clip]),
        null,
        { label: "Copy the recording itself", note: recordingText(clip), icon: "file", run: () => void copyRecordings([clip]) },
        { label: "Show in folder", icon: "folder", run: () => showFile(clip) },
        null,
        {
          label: below.length > 0 ? `Delete all ${all.length}` : "Delete",
          icon: "bin",
          keys: "Del",
          run: () => void remove(all),
        },
      ];
  return <Menu anchor={anchor} at={at} align="right" label="More" onClose={onClose} items={items} />;
}

/** The same for several clips that are selected. */
export function pickedItems(clips: readonly ClipRecord[]): (MenuItem | null)[] {
  const bytes = clips.reduce((sum, c) => sum + c.file_size_bytes, 0);
  const items: (MenuItem | null)[] = [];
  if (clips.length >= 2) {
    items.push(
      {
        label: "Copy for Discord",
        note: "Separate files, up to 10 clips",
        icon: "copy",
        keys: "Ctrl C",
        run: () => askWhatToCopy(toSend([...clips]), { key: BAR }),
      },
      null
    );
  }
  items.push(
    { label: "Copy the recordings themselves", note: sizeText(bytes), icon: "file", run: () => void copyRecordings(clips) },
    null,
    { label: "Make them smaller by a third", note: "Hardly any difference to see", run: () => void shrink(clips, "light") },
    { label: "Make them half the size", note: "Fast scenes get softer", run: () => void shrink(clips, "strong") }
  );
  return items;
}

/** The right mouse button on a card that is selected with others: the menu is for all of them. */
export function PickedMenu({ anchor, at, onClose }: Omit<MoreProps, "cell" | "card" | "away">) {
  const clips = pickedClips();
  const items: (MenuItem | null)[] = [];
  if (clips.length >= 2) {
    items.push({
      label: "Stitch together",
      icon: "stitch",
      run: () => move({ stitchIds: idsOf(clips) }),
    });
  }
  items.push(
    starItem(clips),
    ...pickedItems(clips),
    null,
    { label: `Delete ${clips.length} clips`, icon: "bin", keys: "Del", run: () => void remove(clips) }
  );
  return (
    <Menu
      anchor={anchor}
      at={at}
      label={`${clips.length} clips`}
      onClose={onClose}
      items={items}
    />
  );
}
