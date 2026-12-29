// What to say about a finished job. The words for a picture's quality are the same on the
// length buttons, on the main button of the editor and in the notice afterwards.
import type { JobInfo, JobResult, LengthPlan } from "../types";
import { count, formatBytes } from "./format";

/** "1080p", and "1080 x 1920" for an upright picture, which "1920p" would misname. */
export const pictureSize = (width: number, height: number): string =>
  height > width ? `${width} x ${height}` : `${height}p`;

/** How a copy will look, in a word or two. */
export function qualityWord(plan: Pick<LengthPlan, "width" | "height" | "fps" | "fits" | "soft">): string {
  if (!plan.fits) return "too long";
  if (plan.soft) return "soft in motion";
  if (plan.fps < 50) return "less smooth";
  return Math.min(plan.width, plan.height) >= 1080 ? "sharp" : "good";
}

/** Puts the new state of a job into the list, which is in starting order. */
export function withJob(jobs: JobInfo[], job: JobInfo): JobInfo[] {
  return jobs.some((j) => j.id === job.id)
    ? jobs.map((j) => (j.id === job.id ? job : j))
    : [...jobs, job].sort((a, b) => a.created_ms - b.created_ms);
}

/**
 * The same for an answer to a question: what an event said about a job in the meantime is
 * newer than the answer, so only a job that is not known yet is added.
 */
export const withUnknownJob = (jobs: JobInfo[], job: JobInfo): JobInfo[] =>
  jobs.some((j) => j.id === job.id) ? jobs : withJob(jobs, job);

/** "1080p, 60 fps, 18.2 MB" */
export function describeResult(result: JobResult): string {
  const parts = [formatBytes(result.file_size_bytes)];
  if (result.fps > 0) parts.unshift(`${result.fps} fps`);
  if (result.height > 0) parts.unshift(pictureSize(result.width, result.height));
  return parts.join(", ");
}

/** A copy that is made and not on the clipboard. It waits for somebody to copy it by hand. */
export const isToCopy = (job: JobInfo): boolean =>
  job.kind === "copy_for_discord" && job.state === "done" && job.result?.copied === false;

/** What the button for that says. */
export const copyNowText = (job: JobInfo): string =>
  (job.result?.paths.length ?? 0) > 1 ? "Copy them now" : "Copy it now";

/** What a button says when some of several clips could not be copied; null: all are. */
export function partCopied({ clip_ids, result }: JobInfo): string | null {
  const made = result?.paths.length ?? 0;
  return made > 0 && made < clip_ids.length ? `${made} of ${clip_ids.length} copied. Press Ctrl+V in Discord` : null;
}

/** The notice for a job that worked. */
export function doneMessage(job: JobInfo): string {
  const result = job.result;
  const made = result ? describeResult(result) : "";
  const files = result?.paths.length ?? 0;
  const notes = result?.notes.length ? ` ${result.notes.join(" ")}` : "";
  switch (job.kind) {
    case "copy_for_discord":
      if (result && !result.copied) return `${files > 1 ? "The copies are" : "The copy is"} ready.${notes}`;
      return files > 1
        ? `${count(files, "clip")} copied. One Ctrl+V in Discord sends them all.${notes}`
        : `Copied: ${made}. Press Ctrl+V in Discord.${notes}`;
    case "post_to_channel":
      return `Posted: ${made}.${notes}`;
    case "save_file":
      return `The file is ready: ${made}.${notes}`;
    case "save_as_clip":
      return `In the Library as a clip of its own.${notes}`;
    case "replace_original":
      return `The recording is now the edited version.${notes}`;
    case "shrink":
      return notes.trim() || "The clip takes less room now.";
    case "stitch_clips":
      return result?.clip?.title
        ? `Stitched clip saved: ${result.clip.title}.${notes}`
        : `Stitched clip saved.${notes}`;
  }
}

/** The notice for a job that failed: what it was, and why. */
export function failedMessage(job: JobInfo): string {
  const what: Record<JobInfo["kind"], string> = {
    copy_for_discord: "No copy was made",
    post_to_channel: "It was not posted",
    save_file: "The file was not made",
    save_as_clip: "The clip was not made",
    replace_original: "The recording is unchanged",
    shrink: "The clip is unchanged",
    stitch_clips: "The clips were not stitched",
  };
  return `${job.unsure ? "Not sure that it arrived" : what[job.kind]}: ${job.error ?? "unknown reason"}`;
}
