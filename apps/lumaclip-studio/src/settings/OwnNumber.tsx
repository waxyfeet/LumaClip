import { useState } from "react";
import { Choice, NumberBox, type Option } from "./controls";

interface OwnNumberProps {
  label: string;
  options: readonly Option<number>[];
  value: number;
  onChange: (value: number) => void;
  /** "Another length": lets one type any number between the limits. Omit to disallow custom typing. */
  another?: { name: string; min: number; max: number; unit: string };
  /** What a number that is not among the options is called on the button. */
  format: (value: number) => string;
}

/** A few usual numbers to choose from, or one of one's own. */
export function OwnNumber({ label, options, value, onChange, another, format }: OwnNumberProps) {
  const isUsual = options.some((o) => o.value === value);
  const [isTyping, setTyping] = useState(false);
  const canType = another !== undefined && another.max >= another.min;
  const typingNow = isTyping && canType;
  const showBox = canType && (typingNow || !isUsual);
  return (
    <>
      {showBox && (
        <NumberBox
          label={label}
          value={value}
          onChange={onChange}
          isAskedFor={typingNow}
          min={another.min}
          max={another.max}
          unit={another.unit}
        />
      )}
      <Choice
        label={label}
        options={options}
        value={typingNow ? Number.NaN : value}
        text={isUsual && !typingNow ? undefined : format(value)}
        onChange={(chosen) => {
          setTyping(false);
          onChange(chosen);
        }}
        more={canType ? [{ label: another.name, checked: typingNow || !isUsual, run: () => setTyping(true) }] : []}
      />
    </>
  );
}
