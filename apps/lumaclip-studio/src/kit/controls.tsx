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
 */
export function useJobButton(request: () => JobRequest | null) {
  const [id, setId] = useState<string | null>(null);
  const [starting, setStarting] = useState(false);
  /** What that job was asked to do. */
  const asked = useRef("");
  const job = useJob(id);
  const working = starting || job?.state === "waiting" || job?.state === "running";

  useEffect(() => (id ? watchJob(id) : undefined), [id]);
  useEffect(() => {
    if (job?.state === "cancelled") return setId(null);
    if (job?.state !== "done") return;
    const timer = window.setTimeout(() => setId(null), DONE_MS);
    return () => window.clearTimeout(timer);
  }, [job?.state]);

  const run = async () => {
    const wanted = working ? null : request();
    if (!wanted) return;
    const failed = job?.state === "failed" ? job : null;
    const before = asked.current;
    asked.current = JSON.stringify(wanted);
    setStarting(true);
    // The same once more is that job again. When something else is wanted by now, or it
    // cannot be done again, a new one takes its place.
    const isAgain = failed?.can_retry && before === asked.current;
    const started = await (isAgain ? tryAgain(failed.id) : begin(wanted));
    if (failed && started && started.id !== failed.id) void dismiss(failed.id);
    setStarting(false);
    setId(started?.id ?? null);
  };
  const phase: "idle" | "working" | "done" | "failed" = working
    ? "working"
    : job?.state === "done"
      ? "done"
      : job?.state === "failed"
        ? "failed"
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
  icon: IconName;
  children: ReactNode;
  /** "Copied. Press Ctrl+V in Discord" */
  done: string;
  className?: string;
  disabled?: boolean;
}

/** A button for a job: it fills while the job runs, then says what to do next. */
export function JobButton({ request, icon, children, done, className = "btn", disabled }: JobButtonProps) {
  const { phase, job, run } = useJobButton(request);
  const fill = useRef(0);
  fill.current = phase === "working" ? (job?.progress ?? 0) : 0;
  return (
    <button
      type="button"
      className={`${className} job ${phase}`}
      disabled={disabled}
      aria-busy={phase === "working"}
      title={phase === "failed" ? (job?.error ?? undefined) : undefined}
      style={{ "--fill": `${fill.current * 100}%` } as React.CSSProperties}
      onClick={() => void run()}
    >
      <Icon name={phase === "done" ? "ok" : phase === "failed" ? "warning" : icon} />
      {phase === "working"
        ? jobStage(job)
        : phase === "done"
          ? done
          : phase === "failed"
            ? "Did not work. Try again"
            : children}
    </button>
  );
}
