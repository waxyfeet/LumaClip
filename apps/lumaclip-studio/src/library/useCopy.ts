import { useEffect, useRef } from "react";
import { useJobButton } from "../kit/controls";
import { toast } from "../state/toasts";
import type { JobRequest } from "../types";
import { failedMessage } from "../utils/jobs";

/** A copy for Discord that was chosen in a menu, and how far it is. */
export function useCopy() {
  const wanted = useRef<JobRequest | null>(null);
  const { phase, job, run } = useJobButton(() => wanted.current);
  // The button has no room for the reason.
  useEffect(() => {
    if (phase === "failed" && job) toast(failedMessage(job), { bad: true });
  }, [phase]);
  return {
    phase,
    job,
    start: (request: JobRequest) => {
      wanted.current = request;
      void run();
    },
    again: () => void run(),
  };
}

export type Copy = ReturnType<typeof useCopy>;
