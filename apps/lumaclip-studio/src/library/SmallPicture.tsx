import { pictureOf, smallScreenshot, useLibrary } from "../state/library";
import type { ClipRecord, Screenshot } from "../types";

/** The picture of a clip, else of a screenshot, as small as a line of text; an even surface when there is none. */
export function SmallPicture({ clip, shot }: { clip: ClipRecord | null; shot?: Screenshot | null }) {
  const address = useLibrary((l) => (clip ? pictureOf(clip, l) : shot ? smallScreenshot(shot.id, l) : null));
  return (
    <span className="lib-small">
      {address && (
        <img
          key={address}
          src={address}
          alt=""
          loading="lazy"
          decoding="async"
          draggable={false}
          onError={(e) => (e.currentTarget.hidden = true)}
        />
      )}
    </span>
  );
}
