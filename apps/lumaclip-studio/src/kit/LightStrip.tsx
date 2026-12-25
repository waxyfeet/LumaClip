import { memo } from "react";
import type { ClipRecord } from "../types";
import { lightBars } from "../utils/light";

/**
 * How bright an HDR clip is, along its length: grey is what every screen shows, amber the
 * light that only an HDR screen can show. Nothing for a clip that is not HDR.
 */
export const LightStrip = memo(function LightStrip({
  clip,
  bars = 24,
  height = 18,
}: {
  clip: Pick<ClipRecord, "is_hdr" | "nit_timeline" | "duration_ms" | "sdr_white_nits">;
  bars?: number;
  height?: number;
}) {
  const values = lightBars(clip, bars);
  if (!values) return null;
  const step = 100 / bars;
  const rect = (i: number, from: number, to: number, fill: string) => (
    <rect
      key={`${fill}${i}`}
      x={i * step}
      width={step * 0.84}
      y={(1 - to) * height}
      height={(to - from) * height}
      fill={fill}
    />
  );
  return (
    <svg
      className="strip"
      viewBox={`0 0 100 ${height}`}
      preserveAspectRatio="none"
      style={{ height }}
      aria-hidden="true"
    >
      {values.map((v, i) => rect(i, 0, v.grey, "var(--strip)"))}
      {values.map((v, i) => v.amber > 0 && rect(i, v.grey, v.grey + v.amber, "var(--light)"))}
    </svg>
  );
});
