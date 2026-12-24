import { useEffect, useState } from "react";
import { getRecorderReport } from "../api";
import { useInFront } from "../kit/front";
import type { RecorderReport } from "../types";

const EVERY_MS = 1000;
/** Nobody notices that a panel waits this long; that it grows under the mouse, one does. */
const FIRST_WAIT_MS = 100;

/**
 * What the recorder is doing in figures, asked for once a second while the panel is open
 * and the window in front. Undefined for a blink, then null as long as there is no answer.
 */
export function useReport(): RecorderReport | null | undefined {
  const [report, setReport] = useState<RecorderReport | null>();
  useEffect(() => {
    const timer = window.setTimeout(() => setReport((now) => now ?? null), FIRST_WAIT_MS);
    return () => window.clearTimeout(timer);
  }, []);
  const front = useInFront();
  useEffect(() => {
    if (!front) return;
    let timer = 0;
    let open = true;
    // The next question a second after the answer: a slow PC is not asked faster than it answers.
    const ask = async () => {
      try {
        const now = await getRecorderReport();
        if (open) setReport(now);
      } catch (e) {
        console.error(e);
      }
      if (open) timer = window.setTimeout(() => void ask(), EVERY_MS);
    };
    void ask();
    return () => {
      open = false;
      window.clearTimeout(timer);
    };
  }, [front]);
  return report;
}
