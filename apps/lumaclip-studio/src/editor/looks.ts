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
  { name: "Brighter", tone: { ...natural, exposure: 1.8 } },
  { name: "Vivid", tone: { ...natural, exposure: 1.2, saturation: 1.3, contrast: 1.2 } },
];

/** How far the sliders go: what the exporter takes (`ToneMapParams`). */
export const TONE_RANGE = {
  exposure: { from: 0.5, to: 2 },
  saturation: { from: 0.5, to: 1.6 },
  contrast: { from: 0.7, to: 1.4 },
} as const;

export interface LookFilter {
  saturate: number;
  /** For each colour: what black, white and the steps between them become, evenly spaced. */
  curve: number[];
}

/** Enough steps for a curve without corners. */
const STEPS = 16;

/**
 * What has to be laid over the preview film to show another look: the film is made with the
 * natural one, so only the difference counts. Null: nothing. Contrast is the exporter's own
 * curve. More light lifts everything alike and runs out towards white: a curve laid through
 * what its tone-mapping was measured to do. The exact picture is made by the exporter itself.
 */
export function filterOver(tone: ToneMapParams, natural: ToneMapParams): LookFilter | null {
  const saturate = tone.saturation / (natural.saturation || 1);
  const light = (t: ToneMapParams) => t.exposure / t.target_peak_nits;
  const lift = (light(tone) / light(natural)) ** 0.25;
  const strength = 2 * (tone.contrast - natural.contrast);
  if ([saturate - 1, lift - 1, strength].every((by) => Math.abs(by) < 0.002)) return null;
  const curve = Array.from({ length: STEPS + 1 }, (_, i) => {
    const step = i / STEPS;
    const x = (step * lift) / (1 + (lift - 1) * step ** 3);
    return x + strength * x * (1 - x) * (2 * x - 1);
  });
  return { saturate, curve };
}
