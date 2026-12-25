import { useEffect, useRef, useState } from "react";
import { useJobButton } from "../kit/controls";
import { copyUnderWay, jobs } from "../state/jobs";
import { toast } from "../state/toasts";
import type { ClipRecord, JobRequest } from "../types";
import { failedMessage } from "../utils/jobs";
import { idsOf } from "./actions";

/** A copy of these clips for Discord that was chosen in a menu, and how far it is. */
export function useCopy(clips: readonly ClipRecord[]) {
  const wanted = useRef<JobRequest | null>(null);
  const [known] = useState(() => copyUnderWay(jobs.get(), idsOf(clips))?.id);
  const { phase, job, run } = useJobButton(() => wanted.current, known);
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
