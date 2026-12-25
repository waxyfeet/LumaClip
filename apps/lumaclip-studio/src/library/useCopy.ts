import { useEffect, useRef } from "react";
import { useJobButton, type JobShown } from "../kit/controls";
import { copyUnderWay, jobs } from "../state/jobs";
import { useStore } from "../state/store";
import { toast } from "../state/toasts";
import type { ClipRecord, JobRequest } from "../types";
import { failedMessage } from "../utils/jobs";
import { idsOf } from "./actions";

/** A copy of these clips for Discord that was chosen in a menu, and how far it is. */
export function useCopy(clips: readonly ClipRecord[]) {
  const wanted = useRef<JobRequest | null>(null);
  const { phase, job, run } = useJobButton(() => wanted.current);
  // One that was started elsewhere is shown while it is being made. Its end is a notice.
  const elsewhere = useStore(jobs, (all) => copyUnderWay(all, idsOf(clips)));
  const shown: JobShown = phase === "idle" && elsewhere ? { phase: "working", job: elsewhere } : { phase, job };
  // The button has no room for the reason.
  useEffect(() => {
    if (phase === "failed" && job) toast(failedMessage(job), { bad: true });
  }, [phase]);
  return {
    ...shown,
    start: (request: JobRequest) => {
      wanted.current = request;
      void run();
    },
    /** A click when it did not work, or when it has to be copied by hand. */
    again: () => void run(),
  };
}

export type Copy = ReturnType<typeof useCopy>;
