import { useState } from "react";
import { Choice, NumberBox, type Option } from "./controls";

interface OwnNumberProps {
  label: string;
  options: readonly Option<number>[];
  value: number;
  onChange: (value: number) => void;
  /** "Another length": lets one type any number between the limits. */
  another: { name: string; min: number; max: number; unit: string };
  /** What a number that is not among the options is called on the button. */
  format: (value: number) => string;
}

/** A few usual numbers to choose from, or one of one's own. */
export function OwnNumber({ label, options, value, onChange, another, format }: OwnNumberProps) {
  const isUsual = options.some((o) => o.value === value);
  const [isTyping, setTyping] = useState(false);
  const { name, ...limits } = another;
  return (
    <>
      {(isTyping || !isUsual) && (
        <NumberBox label={label} value={value} onChange={onChange} isAskedFor={isTyping} {...limits} />
      )}
      <Choice
        label={label}
        options={options}
        value={isTyping ? Number.NaN : value}
        text={isUsual && !isTyping ? undefined : format(value)}
        onChange={(chosen) => {
          setTyping(false);
          onChange(chosen);
        }}
        more={[{ label: name, checked: isTyping || !isUsual, run: () => setTyping(true) }]}
      />
    </>
  );
}
