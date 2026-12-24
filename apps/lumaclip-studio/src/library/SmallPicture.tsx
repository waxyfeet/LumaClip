import { pictureOf, useLibrary } from "../state/library";
import type { ClipRecord } from "../types";

/** A clip's picture as small as a line of text; an even surface when there is none. */
export function SmallPicture({ clip }: { clip: ClipRecord | null }) {
  const address = useLibrary((l) => (clip ? pictureOf(clip, l) : null));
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
