// Work that goes on after the click: copies for Discord, posts, files. It belongs to the
// program, not to this window: this is only the list of it.
import { invoke } from "@tauri-apps/api/core";
import { cancelJob, copyExportedFiles, dismissJob, listJobs, retryJob, showInFolder, startJob } from "../api";
import type { JobInfo, JobRequest } from "../types";
import { copyNowText, doneMessage, failedMessage, isToCopy, withJob, withUnknownJob } from "../utils/jobs";
import { putClip, refreshLibrary } from "./library";
import { createStore, useStore } from "./store";
import { dismissKey, toast, toastError } from "./toasts";
import { openClip } from "./view";

export const jobs = createStore<JobInfo[]>([]);

/** Jobs that a button on screen is showing: it tells the end itself. */
const watched = new Map<string, number>();

/**
 * While the function it gives has not been called, the job's end gets no notice, unless there
 * is more to say than that it is done.
 */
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
    if (job.kind === "copy_for_discord") {
      // It takes the place of a copy of these clips that waits to be copied by hand.
      jobs.get().filter((j) => j.id !== job.id && isToCopy(j) && sameClips(j, job.clip_ids)).forEach((j) => void dismiss(j.id));
    }
    return job;
  } catch (e) {
    toastError("That did not start", e);
    return null;
  }
}

export interface StitchClipsOptions {
  clipIds: string[];
  title?: string | null;
  allowConvert?: boolean;
  deleteOriginals?: boolean;
}

/** Starts a `stitch_clips` job through the backend `stitch_clips` command. Null when refused. */
export function stitchClips(options: StitchClipsOptions): Promise<JobInfo | null> {
  const started = before.then(() => startStitch(options));
  before = started;
  return started;
}

async function startStitch({
  clipIds,
  title = null,
  allowConvert = false,
  deleteOriginals = false,
}: StitchClipsOptions): Promise<JobInfo | null> {
  try {
    const job = await invoke<JobInfo>("stitch_clips", {
      clipIds,
      title: title?.trim() ? title.trim() : null,
      allowConvert,
      deleteOriginals,
    });
    jobs.set((now) => withUnknownJob(now, job));
    return job;
  } catch (e) {
    toastError("That did not start", e);
    return null;
  }
}

/**
 * Which of these clips can only be stitched by converting: those trimmed without re-encoding.
 * That is in their files, and not in the Library's list. None when it could not be found out:
 * the job then says it for itself.
 */
export async function stitchPreflight(clipIds: readonly string[]): Promise<string[]> {
  try {
    const ids = await invoke<string[] | null>("stitch_preflight", { clipIds });
    return Array.isArray(ids) ? ids : [];
  } catch {
    return [];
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

/** Puts a finished copy on the clipboard that did not get there. False when that did not work, which has been said then. */
export async function copyNow(job: JobInfo): Promise<boolean> {
  const { result } = job;
  if (!result) return false;
  try {
    await copyExportedFiles(result.paths);
  } catch (e) {
    toastError("Not copied", e);
    return false;
  }
  const copied: JobInfo = { ...job, result: { ...result, copied: true, notes: [] } };
  // Every button that is about it says so now, and a window that opens later need not.
  jobs.set((now) => now.map((j) => (j.id === job.id ? copied : j)));
  void dismissJob(job.id).catch((e) => console.warn(e));
  if (watched.has(job.id)) dismissKey(job.id);
  else toast(doneMessage(copied), { key: job.id });
  return true;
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
  if (watched.has(job.id) && !hasMoreToSay(job)) return;
  if (job.state === "done") {
    const file = job.kind === "save_file" ? job.result?.paths[0] : undefined;
    const stitched = job.kind === "stitch_clips" ? job.result?.clip : null;
    toast(doneMessage(job), {
      key: job.id,
      bad: job.kind === "stitch_clips" && (job.result?.failed_original_deletes ?? 0) > 0,
      action: file
        ? { label: "Show in folder", run: () => void showInFolder(file).catch((e) => toastError("Not shown", e)) }
        : stitched
          ? { label: "Open", run: () => openClip(stitched.id) }
          : isToCopy(job)
            ? { label: copyNowText(job), run: () => void copyNow(job) }
            : undefined,
    });
  } else if (job.state === "failed") {
    toast(failedMessage(job), {
      bad: true,
      action: job.can_retry ? { label: "Try again", run: () => void tryAgain(job.id) } : undefined,
    });
  }
}

/** The button for a copy or a post only has room for "Copied" and "Posted". */
const hasMoreToSay = (job: JobInfo) =>
  job.state === "done" &&
  (job.kind === "copy_for_discord" || job.kind === "post_to_channel") &&
  (isToCopy(job) || !!job.result?.notes.length);

const isUnderWay = (job: JobInfo) => job.state === "waiting" || job.state === "running";

/** Waiting and running jobs, and those with which there is still something to do. */
export const openJobs = (all: readonly JobInfo[]): JobInfo[] =>
  all.filter((j) => isUnderWay(j) || j.state === "failed" || isToCopy(j));

const sameClips = (job: JobInfo, ids: readonly string[]) =>
  job.clip_ids.length === ids.length && job.clip_ids.every((id) => ids.includes(id));

/** The newest copy of just these clips that is waiting or being made. */
export const copyUnderWay = (all: readonly JobInfo[], clipIds: readonly string[]): JobInfo | undefined =>
  all.filter((j) => j.kind === "copy_for_discord" && isUnderWay(j) && sameClips(j, clipIds)).at(-1);

/** The newest post of this clip in this channel that is under way, or may have arrived. */
export const openPost = (all: readonly JobInfo[], clipId: string, channelId: string): JobInfo | undefined =>
  all.filter((j) => j.webhook_id === channelId && j.clip_ids.includes(clipId) && (isUnderWay(j) || j.unsure)).at(-1);

export const useJob = (id: string | null): JobInfo | null =>
  useStore(jobs, (all) => all.find((j) => j.id === id) ?? null);
