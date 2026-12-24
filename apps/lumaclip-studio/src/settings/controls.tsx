// The controls of Settings that the rest of the window does not need.
import { useEffect, useRef, useState, type ReactNode } from "react";
import { Icon } from "../kit/icons";
import { Menu, type MenuItem } from "../kit/Popover";
import { toastError } from "../state/toasts";

export interface Option<T> {
  value: T;
  name: string;
  /** What choosing it means. */
  note?: string;
  disabled?: boolean;
}

interface ChoiceProps<T> {
  /** Read out before the value. */
  label: string;
  options: readonly Option<T>[];
  value: T;
  onChange: (value: T) => void;
  /** Said instead of the chosen name. */
  text?: string;
  /** More that can be done, under a line. */
  more?: MenuItem[];
  foot?: ReactNode;
  disabled?: boolean;
}

/** The chosen value as a button; a click shows all there are, and what each one means. */
export function Choice<T extends string | number | null>({
  label,
  options,
  value,
  onChange,
  text,
  more = [],
  foot,
  disabled,
}: ChoiceProps<T>) {
  const button = useRef<HTMLButtonElement>(null);
  const [open, setOpen] = useState(false);
  const shown = text ?? options.find((o) => o.value === value)?.name ?? String(value ?? "");
  return (
    <>
      <button
        ref={button}
        type="button"
        className="set-value"
        aria-haspopup="menu"
        aria-expanded={open}
        aria-label={`${label}: ${shown}`}
        disabled={disabled}
        onClick={() => setOpen(!open)}
      >
        <span className="cut" title={shown.length > 28 ? shown : undefined}>
          {shown}
        </span>
        <Icon name="down" size={15} />
      </button>
      {open && (
        <Menu
          anchor={button}
          align="right"
          label={label}
          onClose={() => setOpen(false)}
          items={[
            ...options.map((o) => ({
              label: o.name,
              note: o.note,
              checked: o.value === value,
              disabled: o.disabled,
              run: () => onChange(o.value),
            })),
            ...(more.length > 0 ? [null, ...more] : []),
          ]}
          foot={foot}
        />
      )}
    </>
  );
}

interface NumberBoxProps {
  label: string;
  value: number;
  min: number;
  max: number;
  unit: string;
  onChange: (value: number) => void;
  /** It has just appeared because the user asked for a number of their own. */
  isAskedFor?: boolean;
}

/**
 * A whole number that is typed. Every number inside the limits counts at once; what is left
 * outside them goes to the nearest one, and an empty field back to what it was.
 */
export function NumberBox({ label, value, min, max, unit, onChange, isAskedFor }: NumberBoxProps) {
  const field = useRef<HTMLInputElement>(null);
  const [typed, setTyped] = useState<string | null>(null);
  const read = (text: string) => (/^\s*\d+\s*$/.test(text) ? Number(text) : null);
  const typedNumber = typed === null ? null : read(typed);
  const isOutside = typed !== null && (typedNumber === null || typedNumber < min || typedNumber > max);

  useEffect(() => {
    if (isAskedFor) field.current?.select();
  }, [isAskedFor]);

  const step = (by: number) => {
    const to = Math.min(max, Math.max(min, (typedNumber ?? value) + by));
    setTyped(null);
    onChange(to);
  };
  return (
    <label className="set-number" data-outside={isOutside || undefined}>
      <input
        ref={field}
        type="text"
        inputMode="numeric"
        size={String(max).length}
        aria-label={`${label}, ${unit}`}
        aria-invalid={isOutside || undefined}
        title={`${min} to ${max.toLocaleString("en")} ${unit}`}
        value={typed ?? String(value)}
        onChange={(e) => {
          setTyped(e.target.value);
          const n = read(e.target.value);
          if (n !== null && n >= min && n <= max) onChange(n);
        }}
        onKeyDown={(e) => {
          if (e.key !== "ArrowUp" && e.key !== "ArrowDown") return;
          e.preventDefault();
          step((e.key === "ArrowUp" ? 1 : -1) * (e.shiftKey ? 10 : 1));
        }}
        onBlur={() => {
          if (typedNumber !== null && isOutside) onChange(Math.min(max, Math.max(min, typedNumber)));
          setTyped(null);
        }}
      />
      <span>{unit}</span>
    </label>
  );
}

/** What is wrong with a typed folder or file, or null. `optional`: it may be left empty. */
export function pathProblem(path: string, optional: boolean): string | null {
  const text = path.trim();
  if (!text) return optional ? null : "Choose a folder.";
  return /^([a-z]:[\\/]|\\\\[^\\]+\\[^\\]+)/i.test(text)
    ? null
    : "Write the whole path, with the drive at the start: D:\\Videos";
}

interface PathFieldProps {
  label: string;
  value: string;
  onChange: (path: string) => void;
  /** Opens Windows' own dialog; null: nothing was chosen. */
  pick: () => Promise<string | null>;
  /** Shows the folder in Explorer. */
  open?: () => Promise<void>;
  /** What an empty field stands for. */
  empty?: string;
}

/** A folder or a file: typed, pasted, or looked for. */
export function PathField({ label, value, onChange, pick, open, empty }: PathFieldProps) {
  return (
    <div className="set-path">
      <input
        type="text"
        spellCheck={false}
        aria-label={label}
        placeholder={empty}
        title={value || undefined}
        value={value}
        onChange={(e) => onChange(e.target.value)}
      />
      <button
        type="button"
        className="set-value"
        onClick={() =>
          void pick()
            .then((chosen) => chosen && onChange(chosen))
            .catch(console.error)
        }
      >
        <Icon name="folder" size={16} />
        Choose
      </button>
      {open && (
        <button type="button" className="set-value" onClick={() => void open().catch((e) => toastError("The folder could not be opened", e))}>
          Open
        </button>
      )}
    </div>
  );
}
