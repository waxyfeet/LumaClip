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

/**
 * What is in a track that its name does not say; null when the name says it all. A clip of
 * the desktop has no game: there the whole PC is in the track of the game, and the voice chat
 * is left out of the other one (`open_source` in crates/lumaclip-audio/src/lane.rs).
 */
export function laneNote(stored: string, gameExe: string): string | null {
  const name = laneName(stored);
  if (gameExe.toLowerCase() === "explorer.exe") {
    return name === "Game" ? "The whole PC, because no game ran: your friends' voices and LumaClip's own sounds too" : null;
  }
  return name === "Music and browser" ? "Everything except the game: your friends' voices and LumaClip's own sounds too" : null;
}

/** What the button of a track says about itself. `sent`: the stored names of all that are on. */
export function laneTitle(stored: string, gameExe: string, isOn: boolean, sent: readonly string[]): string {
  const note = laneNote(stored, gameExe);
  if (isOn) return note ? `On. ${note}` : "On";
  const also = sent.find((other) => laneNote(other, gameExe) !== null);
  return also !== undefined && laneName(stored) === "Voice chat"
    ? `Off, but your friends' voices are also in "${laneName(also)}"`
    : "Off: it is not sent";
}
