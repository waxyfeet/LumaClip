// What an export comes out as: sizes, crops, ready-made choices.
import type { AspectPreset, CropSettings, OutputOptions } from "../types";
import { formatBytes } from "./format";

/** "120.0 MB to 84.2 MB, 30% smaller": what a shrink saved, in the app's own units. */
export function shrinkSaving(beforeBytes: number, afterBytes: number): string {
  const percent =
    beforeBytes > 0 ? Math.round(((beforeBytes - afterBytes) / beforeBytes) * 100) : 0;
  return `${formatBytes(beforeBytes)} to ${formatBytes(afterBytes)}, ${percent}% smaller`;
}

/** Sizes the size-fitter offers as buttons, in MB; any other size can be typed. */
export const SIZE_CHOICES_MB = [10, 20, 25, 50, 100];

/** Range of a typed size, in MB. */
export const CUSTOM_SIZE_MIN_MB = 5;

export const CUSTOM_SIZE_MAX_MB = 500;

/** A typed size as a whole number of MB within the allowed range, or null. */
export function parseCustomSizeMb(text: string): number | null {
  if (!/^\s*\d+\s*$/.test(text)) return null;
  const mb = Number(text);
  return mb >= CUSTOM_SIZE_MIN_MB && mb <= CUSTOM_SIZE_MAX_MB ? mb : null;
}

/** NVENC's H.264 encoder cannot take a picture wider or taller than this many pixels. */
export const H264_MAX_DIMENSION = 4096;

/** No picture is made smaller than this on its short side. */
const SMALLEST_SIDE = 720;

/**
 * The size an SDR export of a `width` x `height` picture comes out at under a height limit,
 * as the exporter computes it: the short side never below 720, never enlarged, even numbers.
 *
 * `cropRatio` is the ratio (width over height) of the crop that made this picture, or null
 * when it was not cropped. A cropped picture is scaled to the crop's own shape: the crop
 * box is cut to even numbers and is slightly off it.
 */
export function exportPictureSize(
  width: number,
  height: number,
  maxHeight: number | null,
  cropRatio: number | null = null
): { width: number; height: number } {
  const ratio = cropRatio ?? width / Math.max(1, height);
  const smallest = ratio < 1 ? Math.ceil(SMALLEST_SIDE / ratio) : SMALLEST_SIDE;
  const cap = maxHeight === null ? null : Math.max(smallest, maxHeight);
  if (cap === null || height <= cap) return { width, height };
  const h = cap - (cap % 2);
  if (cropRatio !== null) {
    const nearestEven = Math.round((h * cropRatio) / 2) * 2;
    return { width: Math.min(Math.max(2, nearestEven), Math.max(2, width)), height: h };
  }
  const w = Math.max(2, Math.round((width * h) / Math.max(1, height)));
  return { width: w - (w % 2), height: h };
}

/** Whether a crop to `ratio` changes a `width` x `height` picture, as the exporter decides it. */
export function cropApplies(width: number, height: number, ratio: number | null): boolean {
  return ratio !== null && width >= 4 && height >= 4 && Math.abs(width / height - ratio) >= 0.01;
}

/**
 * The size of the picture after a crop to `ratio` (width over height; null for none), as
 * the exporter cuts it: the largest even-sized box of that shape inside the picture.
 */
export function exportCropSize(
  width: number,
  height: number,
  ratio: number | null
): { width: number; height: number } {
  const even = (n: number) => n - (n % 2);
  if (ratio === null || !cropApplies(width, height, ratio)) return { width, height };
  if (width / height > ratio) {
    const h = Math.max(2, even(height));
    return { width: Math.min(Math.max(2, even(Math.round(h * ratio))), even(width)), height: h };
  }
  const w = Math.max(2, even(width));
  return { width: w, height: Math.min(Math.max(2, even(Math.round(w / ratio))), even(height)) };
}

/** Width over height of a shape; null for the picture as it was recorded. */
export function ratioOf(aspect: AspectPreset): number | null {
  switch (aspect) {
    case "ratio16x9":
      return 16 / 9;
    case "ratio9x16":
      return 9 / 16;
    case "ratio1x1":
      return 1;
    case "original":
      return null;
  }
}

export interface CropBox {
  x: number;
  y: number;
  width: number;
  height: number;
}

/**
 * The part of a `width` x `height` picture that a crop keeps, in its pixels, as the
 * exporter cuts it (`compute_crop_rect`); null when it keeps all of it.
 */
export function cropBox(
  width: number,
  height: number,
  crop: CropSettings | null | undefined
): CropBox | null {
  const ratio = crop ? ratioOf(crop.aspect) : null;
  if (!crop || !cropApplies(width, height, ratio)) return null;
  const size = exportCropSize(width, height, ratio);
  const place = (room: number, pan: number) => {
    const at = Math.round(room * Math.min(1, Math.max(0, pan)));
    return Math.min(at - (at % 2), room);
  };
  return {
    x: place(width - size.width, crop.pan_x),
    y: place(height - size.height, crop.pan_y),
    ...size,
  };
}

/** The same crop with its box's corner at `x`, `y`, as near as the picture allows. */
export function cropTo(
  width: number,
  height: number,
  crop: CropSettings,
  x: number,
  y: number
): CropSettings {
  const box = cropBox(width, height, crop);
  if (!box) return crop;
  const pan = (at: number, room: number) => (room > 0 ? Math.min(1, Math.max(0, at / room)) : 0.5);
  return { ...crop, pan_x: pan(x, width - box.width), pan_y: pan(y, height - box.height) };
}

/** A resolution an export can be scaled down to: the height limit to send and its name. */
export interface ResolutionChoice {
  maxHeight: number;
  label: string;
}

/**
 * The resolutions a `width` x `height` picture can be scaled down to. A landscape or square
 * picture is named by its height (1080p); an upright one is limited by its long side and
 * named by its size (1080 x 1920), since "1080p" would be read as its width.
 */
export function resolutionChoices(
  width: number,
  height: number,
  cropRatio: number | null = null
): ResolutionChoice[] {
  const upright = height > width;
  return smallerChoices(upright ? [2560, 1920, 1280] : [1440, 1080, 720], height).map((h) => {
    const size = exportPictureSize(width, height, h, cropRatio);
    return { maxHeight: h, label: upright ? `${size.width} x ${size.height}` : `${h}p` };
  });
}

/** A limit that is one of `choices`, or none: a limit that would change nothing is dropped. */
export function limitAmong(limit: number | null | undefined, choices: number[]): number | null {
  return limit != null && choices.includes(limit) ? limit : null;
}

/** For phones: 1080 pixels on the short side, and H.264, which plays everywhere. */
export const forPhones = (upright: boolean): OutputOptions => ({
  quality: "best",
  codec: "h264",
  max_height: upright ? 1920 : 1080,
  max_fps: 60,
});

/** Heights (and frame rates) an export can be reduced to: those below the clip's own. */
export function smallerChoices(choices: number[], own: number): number[] {
  return choices.filter((c) => c < own);
}
