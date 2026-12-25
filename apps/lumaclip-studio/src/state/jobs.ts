// Work that goes on after the click: copies for Discord, posts, files. It belongs to the
// program, not to this window: this is only the list of it.
import { cancelJob, dismissJob, listJobs, retryJob, showInFolder, startJob } from "../api";
import type { JobInfo, JobRequest } from "../types";
import { doneMessage, failedMessage, withJob, withUnknownJob } from "../utils/jobs";
import { putClip, refreshLibrary } from "./library";
import { createStore, useStore } from "./store";
import { toast, toastError } from "./toasts";

export const jobs = createStore<JobInfo[]>([]);

/** Jobs that a button on screen is showing: it tells the end itself. */
const watched = new Map<string, number>();

/** While the function it gives has not been called, the job's end gets no notice. */
export function watchJob(id: string): () => void {
  watched.set(id, (watched.get(id) ?? 0) + 1);
  return () => {
    const left = (watched.get(id) ?? 1) - 1;
    if (left > 0) watched.set(id, left);
    else watched.delete(id);
  };
}

/** The program hears of one press after the other: of several copies the last one counts. */
let before: Promise<unknown> = Promise.resolve();

/** Starts a job. Null when it was refused, which has been said then. */
export function begin(request: JobRequest): Promise<JobInfo | null> {
  const started = before.then(() => start(request));
  before = started;
  return started;
}

async function start(request: JobRequest): Promise<JobInfo | null> {
  try {
    const job = await startJob(request);
    jobs.set((now) => withUnknownJob(now, job));
    return job;
  } catch (e) {
    toastError("That did not start", e);
    return null;
  }
}

export async function cancel(id: string) {
  try {
    await cancelJob(id);
  } catch (e) {
    toastError("Not stopped", e);
  }
}

/** Does a failed job once more, as it was. Null when that was refused, which has been said then. */
export async function tryAgain(id: string): Promise<JobInfo | null> {
  const failed = jobs.get().find((j) => j.id === id);
  try {
    const job = await retryJob(id);
    // What an event said about it in the meantime is newer than this answer.
    jobs.set((now) => now.map((j) => (j === failed ? job : j)));
    return job;
  } catch (e) {
    toastError("That did not start", e);
    return null;
  }
}

/** Takes a job that is over off the list, and off the disk what a failed one left. */
export async function dismiss(id: string) {
  jobs.set((now) => now.filter((j) => j.id !== id));
  await dismissJob(id).catch((e) => console.warn(e));
}

/** For a window that opens while work is under way. */
export async function readJobs() {
  try {
    const now = await listJobs();
    jobs.set((known) => now.reduce(withUnknownJob, known));
  } catch (e) {
    console.error(e);
  }
}

/** The program says how a job is doing. */
export function jobChanged(job: JobInfo) {
  const before = jobs.get().find((j) => j.id === job.id);
  jobs.set((now) => withJob(now, job));
  if (before?.state === job.state) return;
  if (job.state === "done") {
    if (job.result?.clip) putClip(job.result.clip);
    if (job.kind !== "copy_for_discord" && job.kind !== "post_to_channel") void refreshLibrary();
  }
  if (watched.has(job.id)) return;
  if (job.state === "done") {
    const file = job.kind === "save_file" ? job.result?.paths[0] : undefined;
    toast(doneMessage(job), {
      action: file
        ? { label: "Show in folder", run: () => void showInFolder(file).catch((e) => toastError("Not shown", e)) }
        : undefined,
    });
  } else if (job.state === "failed") {
    toast(failedMessage(job), {
      bad: true,
      action: job.can_retry ? { label: "Try again", run: () => void tryAgain(job.id) } : undefined,
    });
  }
}

/** Waiting and running jobs, and failed ones that can still be tried again. */
export const openJobs = (all: readonly JobInfo[]): JobInfo[] =>
  all.filter((j) => j.state === "waiting" || j.state === "running" || j.state === "failed");

/** The newest copy of just these clips that is waiting or being made. */
export const copyUnderWay = (all: readonly JobInfo[], clipIds: readonly string[]): JobInfo | undefined =>
  all
    .filter(
      (j) =>
        j.kind === "copy_for_discord" &&
        (j.state === "waiting" || j.state === "running") &&
        j.clip_ids.length === clipIds.length &&
        j.clip_ids.every((id) => clipIds.includes(id))
    )
    .at(-1);

export const useJob = (id: string | null): JobInfo | null =>
  useStore(jobs, (all) => all.find((j) => j.id === id) ?? null);
