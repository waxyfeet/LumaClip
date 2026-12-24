// The sound tracks of a clip by the names the user knows. The stored names stay as they are.
const NAMES: [RegExp, string][] = [
  [/^game/i, "Game"],
  [/^voice/i, "Voice chat"],
  [/^mic/i, "My microphone"],
  [/^(other|desktop)/i, "Music and browser"],
];

/** "Voice" is "Voice chat", "Other" is "Music and browser"; a name LumaClip did not give stays. */
export const laneName = (stored: string): string =>
  NAMES.find(([like]) => like.test(stored.trim()))?.[1] ?? stored;
