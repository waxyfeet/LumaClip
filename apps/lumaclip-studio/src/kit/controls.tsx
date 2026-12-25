// The small controls that every screen uses the same way.
import { useEffect, useRef, useState, type ReactNode } from "react";
import { begin, dismiss, tryAgain, useJob, watchJob } from "../state/jobs";
import type { JobInfo, JobRequest } from "../types";
import { Icon, type IconName } from "./icons";

interface SegmentedProps<T> {
  label: string;
  options: readonly { value: T; label: ReactNode; note?: string }[];
  /** Null: none of them. */
  value: T | null;
  onChange: (value: T) => void;
  disabled?: boolean;
}

/** One of a few choices, all of them in sight. */
export function Segmented<T extends string | number>({
  label,
  options,
  value,
  onChange,
  disabled,
}: SegmentedProps<T>) {
  return (
    <div className="seg" role="group" aria-label={label}>
      {options.map((o) => (
        <button
          key={o.value}
          type="button"
          aria-pressed={o.value === value}
          disabled={disabled}
          onClick={() => onChange(o.value)}
        >
          {o.label}
          {o.note && <small>{o.note}</small>}
        </button>
      ))}
    </div>
  );
}

interface SwitchProps {
  on: boolean;
  onChange: (on: boolean) => void;
  /** Read out; the visible name stands next to it. */
  label: string;
  disabled?: boolean;
}

export function Switch({ on, onChange, label, disabled }: SwitchProps) {
  return (
    <button
      type="button"
      className="switch"
      role="switch"
      aria-checked={on}
      aria-label={label}
      disabled={disabled}
      onClick={() => onChange(!on)}
    />
  );
}

const DONE_MS = 4500;

/**
 * Starts a job and follows it: `phase` for how a button looks, `job` for what it says.
 * The end is only told here while the component is on screen; after that it is a notice.
 * `known`: a job from before that it goes on with. It was started elsewhere, so its end is a
 * notice as well.
 */
export function useJobButton(request: () => JobRequest | null, known: string | null = null) {
  const [id, setId] = useState(known);
  const [starting, setStarting] = useState(false);
  /** What that job was asked to do. */
  const asked = useRef("");
  const job = useJob(id);
  const working = starting || job?.state === "waiting" || job?.state === "running";

  useEffect(() => (id && id !== known ? watchJob(id) : undefined), [id]);
  useEffect(() => {
    if (job?.state === "cancelled") return setId(null);
    if (job?.state !== "done") return;
    const timer = window.setTimeout(() => setId(null), DONE_MS);
    return () => window.clearTimeout(timer);
  }, [job?.state]);

  const run = async () => {
    if (job?.unsure) {
      // Doing it once more takes a click on what the button says then.
      void dismiss(job.id);
      return setId(null);
    }
    const wanted = request();
    // While a copy is being made the program is asked all the same: it goes on with it when
    // this is the same once more, and makes the new one instead when something else is wanted.
    if (!wanted || (working && wanted.kind !== "copy_for_discord")) return;
    const text = JSON.stringify(wanted);
    const failed = job?.state === "failed" ? job : null;
    setStarting(true);
    // The same once more is that job again. When something else is wanted by now, or it
    // cannot be done again, a new one takes its place.
    const isAgain = failed?.can_retry && text === asked.current;
    const started = await (isAgain ? tryAgain(failed.id) : begin(wanted));
    if (failed && started && started.id !== failed.id) void dismiss(failed.id);
    setStarting(false);
    // It was refused, and what is under way goes on.
    if (!started && working) return;
    asked.current = text;
    setId(started?.id ?? null);
  };
  const phase: "idle" | "working" | "done" | "failed" | "unsure" = working
    ? "working"
    : job?.state === "done"
      ? "done"
      : job?.state === "failed"
        ? job.unsure
          ? "unsure"
          : "failed"
        : "idle";
  return { phase, job, run };
}

/** What a button says while its job runs: "Making the copy, 42 %". */
export function jobStage(job: JobInfo | null): string {
  if (!job || job.state === "waiting") return job?.stage || "Starting";
  return job.progress === null ? job.stage : `${job.stage}, ${Math.round(job.progress * 100)} %`;
}

interface JobButtonProps {
  request: () => JobRequest | null;
  /** See `useJobButton`. */
  known?: string | null;
  icon: IconName;
  children: ReactNode;
  /** "Copied. Press Ctrl+V in Discord" */
  done: string;
  className?: string;
  disabled?: boolean;
}

/**
 * A button for a job: it fills while the job runs, then says what to do next. Why something
 * did not work stands below it.
 */
export function JobButton({ request, known, icon, children, done, className = "btn", disabled }: JobButtonProps) {
  const { phase, job, run } = useJobButton(request, known);
  const fill = useRef(0);
  fill.current = phase === "working" ? (job?.progress ?? 0) : 0;
  const wrong = phase === "failed" || phase === "unsure";
  return (
    <>
      <button
        type="button"
        className={`${className} job ${phase}`}
        disabled={disabled}
        aria-busy={phase === "working"}
        style={{ "--fill": `${fill.current * 100}%` } as React.CSSProperties}
        // The second half of a double click was not meant for what the button says by then.
        onClick={(e) => e.detail < 2 && void run()}
      >
        <Icon name={phase === "done" ? "ok" : wrong ? "warning" : icon} />
        {phase === "working"
          ? jobStage(job)
          : phase === "done"
            ? done
            : phase === "failed"
              ? "Did not work. Try again"
              : phase === "unsure"
                ? "Not sure that it arrived"
                : children}
      </button>
      {wrong && (
        <p className="bad small selectable" role="alert">
          {job?.error}
        </p>
      )}
    </>
  );
}
