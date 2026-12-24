// How an HDR clip looks on a normal screen: the three looks to choose from, and showing one
// over the preview film.
import type { ToneMapParams } from "../types";

/** `ToneMapParams::default()` in crates/lumaclip-export, for when it cannot be asked. */
export const USUAL_TONE: ToneMapParams = {
  algorithm: "bt2390",
  target_peak_nits: 203,
  exposure: 1,
  saturation: 1.05,
  contrast: 1,
};

export interface Look {
  name: string;
  tone: ToneMapParams;
}

/** `natural` is what the program does by itself; the others go out from it. */
export const looksFrom = (natural: ToneMapParams): Look[] => [
  { name: "Natural", tone: natural },
  { name: "Brighter", tone: { ...natural, exposure: 1.4 } },
  { name: "Vivid", tone: { ...natural, exposure: 1.1, saturation: 1.35, contrast: 1.12 } },
];

/** How far the sliders go: what the exporter takes (`ToneMapParams`). */
export const TONE_RANGE = {
  exposure: { from: 0.5, to: 2 },
  saturation: { from: 0.5, to: 1.6 },
  contrast: { from: 0.7, to: 1.5 },
} as const;

export interface LookFilter {
  saturate: number;
  /** For each colour: value times `slope` plus `lift`. */
  slope: number;
  lift: number;
}

/**
 * What has to be laid over the preview film to show another look: the film is made with the
 * natural one, so only the difference counts. Null: nothing. The same sums as the
 * exporter's picture filter; the exact picture is made by the exporter itself.
 */
export function filterOver(tone: ToneMapParams, natural: ToneMapParams): LookFilter | null {
  const saturate = tone.saturation / (natural.saturation || 1);
  const slope = tone.contrast / (natural.contrast || 1);
  const lift = (tone.exposure - natural.exposure) * 0.25;
  const none = Math.abs(saturate - 1) < 0.005 && Math.abs(slope - 1) < 0.005 && Math.abs(lift) < 0.002;
  return none ? null : { saturate, slope, lift };
}
