import { useState } from "react";
import { pictureOf, useLibrary } from "../state/library";
import type { ClipRecord } from "../types";

/**
 * The picture of a clip's moment. While there is none, or when it cannot be shown, an even
 * surface with the game's name stands in its place, and nothing claims to be working on it.
 */
export function Picture({ clip }: { clip: ClipRecord }) {
  const address = useLibrary((l) => pictureOf(clip, l));
  const [broken, setBroken] = useState<string | null>(null);
  if (!address || broken === address) return <span className="lib-none">{clip.game_name}</span>;
  return (
    <img
      src={address}
      alt=""
      loading="lazy"
      decoding="async"
      draggable={false}
      onError={() => setBroken(address)}
    />
  );
}
