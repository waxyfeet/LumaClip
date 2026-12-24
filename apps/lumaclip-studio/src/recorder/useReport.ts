import { useEffect, useState } from "react";
import { getRecorderReport } from "../api";
import { useInFront } from "../kit/front";
import type { RecorderReport } from "../types";

const EVERY_MS = 1000;

/**
 * What the recorder is doing in figures, asked for once a second while the panel is open
 * and the window in front. Null until the first answer.
 */
export function useReport(): RecorderReport | null {
  const [report, setReport] = useState<RecorderReport | null>(null);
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
