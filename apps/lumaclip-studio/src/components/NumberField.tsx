import { useEffect, useState, type CSSProperties } from "react";

/** Parses a typed value to an integer inside [min, max]; empty or non-numeric gives `fallback`. */
export function clampInt(raw: string, min: number, max: number, fallback: number): number {
  if (raw.trim() === "") return fallback;
  const n = Math.round(Number(raw));
  if (!Number.isFinite(n)) return fallback;
  return Math.min(max, Math.max(min, n));
}

interface NumberFieldProps {
  value: number;
  min: number;
  max: number;
  /** Used when the field is left empty or holds something that is not a number. */
  fallback: number;
  onCommit: (value: number) => void;
  style?: CSSProperties;
  ariaLabel?: string;
}

/**
 * Integer input that can actually be typed into. Clamping on every keystroke (the previous
 * behaviour) rewrote "4" to the minimum before the second digit of "45" arrived, so values
 * could only be changed with the spinner. Here the text is free while typing; a value is
 * committed as soon as it is valid, and clamped when the field loses focus.
 */
export function NumberField({
  value,
  min,
  max,
  fallback,
  onCommit,
  style,
  ariaLabel,
}: NumberFieldProps) {
  const [text, setText] = useState(String(value));
  useEffect(() => {
    setText((prev) => (clampInt(prev, min, max, fallback) === value ? prev : String(value)));
  }, [value, min, max, fallback]);

  const commit = () => {
    const n = clampInt(text, min, max, fallback);
    setText(String(n));
    if (n !== value) onCommit(n);
  };

  return (
    <input
      type="number"
      inputMode="numeric"
      aria-label={ariaLabel}
      min={min}
      max={max}
      step={1}
      style={style}
      value={text}
      onChange={(e) => {
        const raw = e.target.value;
        setText(raw);
        const n = Number(raw);
        if (raw.trim() !== "" && Number.isInteger(n) && n >= min && n <= max && n !== value) {
          onCommit(n);
        }
      }}
      onBlur={commit}
      onKeyDown={(e) => {
        if (e.key === "Enter") commit();
      }}
    />
  );
}
