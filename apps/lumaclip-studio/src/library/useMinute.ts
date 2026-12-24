import { isInFront } from "../state/start";
import { telemetry } from "../state/recorder";
import { useStore } from "../state/store";

let last = 0;

/**
 * The minute it is, for "Tonight" and the line that goes on until now. Follows the
 * recorder's status, so that there is no clock of its own, and stands still while the
 * window is not in front.
 */
export const useMinute = (): number =>
  useStore(telemetry, () => {
    if (last === 0 || isInFront()) last = Math.floor(Date.now() / 60_000);
    return last;
  });
