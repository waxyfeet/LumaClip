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

/** What is in a track that its name does not say; null when the name says it all. */
export const laneNote = (stored: string): string | null =>
  laneName(stored) === "Music and browser"
    ? "Everything except the game: your friends' voices and LumaClip's own sounds too"
    : null;

/** What the button of a track says about itself. `sent`: the stored names of all that are on. */
export function laneTitle(stored: string, isOn: boolean, sent: readonly string[]): string {
  const note = laneNote(stored);
  if (isOn) return note ? `On. ${note}` : "On";
  return laneName(stored) === "Voice chat" && sent.some((other) => laneNote(other) !== null)
    ? "Off, but your friends' voices are also in Music and browser"
    : "Off: it is not sent";
}
