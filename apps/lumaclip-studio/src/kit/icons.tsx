// The window's icons: 18 x 18, drawn with one line width. Add to them in the same style
// when one is missing.
import type { ReactNode } from "react";

const ICONS = {
  search: <><circle cx="8" cy="8" r="5" /><path d="m12 12 4 4" /></>,
  copy: <><rect x="6" y="6" width="9" height="9" rx="2" /><path d="M12 6V4.5A1.5 1.5 0 0 0 10.5 3h-6A1.5 1.5 0 0 0 3 4.5v6A1.5 1.5 0 0 0 4.5 12H6" /></>,
  star: <path d="m9 2.6 2 4.2 4.6.6-3.4 3.2.9 4.6L9 13l-4.1 2.2.9-4.6L2.4 7.4 7 6.8z" />,
  bin: <path d="M3 5h12M7 5V3h4v2M5 5l.7 10h6.6L13 5" />,
  gear: <><path d="M3 5.5h6M13 5.5h2M3 12.5h2M9 12.5h6" /><circle cx="11" cy="5.5" r="1.9" /><circle cx="7" cy="12.5" r="1.9" /></>,
  down: <path d="m5 7 4 4 4-4" />,
  up: <path d="m5 11 4-4 4 4" />,
  arrowUp: <path d="M9 14V4M5 8l4-4 4 4" />,
  arrowDown: <path d="M9 4v10M5 10l4 4 4-4" />,
  enter: <path d="M14 4.5V8a2 2 0 0 1-2 2H4m3-3-3 3 3 3" />,
  close: <path d="m4.5 4.5 9 9m0-9-9 9" />,
  back: <path d="m11 4-5 5 5 5" />,
  forward: <path d="m7 4 5 5-5 5" />,
  play: <path d="M6 3.8v10.4L14 9z" fill="currentColor" />,
  pause: <path d="M6.5 4v10M11.5 4v10" strokeWidth="2.6" />,
  undo: <path d="M4 7h7a4 4 0 0 1 0 8H8M4 7l3-3M4 7l3 3" />,
  redo: <path d="M14 7H7a4 4 0 0 0 0 8h3M14 7l-3-3m3 3-3 3" />,
  record: <><circle cx="9" cy="9" r="6" /><circle cx="9" cy="9" r="2.5" fill="currentColor" /></>,
  dots: <path d="M4 9h.01M9 9h.01M14 9h.01" strokeWidth="2.6" />,
  phone: <><rect x="5" y="2" width="8" height="14" rx="2" /><path d="M8.3 13.5h1.4" /></>,
  send: <path d="M3 13c.6-4 3.2-6 7-6V4l5 5-5 5v-3c-3 0-5.2.4-7 2z" />,
  file: <path d="M5 2.5h5L13.5 6v9.5H5zM10 2.5V6h3.5" />,
  folder: <path d="M2.5 5.5A1.5 1.5 0 0 1 4 4h3l1.8 2H14a1.5 1.5 0 0 1 1.5 1.5V13a1.5 1.5 0 0 1-1.5 1.5H4A1.5 1.5 0 0 1 2.5 13z" />,
  tall: <rect x="6" y="2" width="6" height="14" rx="1.5" />,
  wide: <rect x="2" y="5" width="14" height="8" rx="1.5" />,
  square: <rect x="3.5" y="3.5" width="11" height="11" rx="1.5" />,
  ok: <path d="m4 9.5 3.2 3.2L14 6" />,
  crop: <path d="M5.5 2v10.5H16M2 5.5h10.5V16" />,
  cut: <><circle cx="5" cy="5" r="2" /><circle cx="5" cy="13" r="2" /><path d="m6.7 6.2 8 6.3M6.7 11.8l8-6.3" /></>,
  mark: <path d="M9 3.5 14.5 9 9 14.5 3.5 9z" fill="currentColor" />,
  film: <><rect x="2.5" y="4" width="13" height="10" rx="1.5" /><path d="M6 4v10M12 4v10" /></>,
  camera: <><path d="M3 6h2.4l1.1-1.7h5L12.6 6H15a1 1 0 0 1 1 1v6.5a1 1 0 0 1-1 1H3a1 1 0 0 1-1-1V7a1 1 0 0 1 1-1z" /><circle cx="9" cy="10" r="2.6" /></>,
  volume: <path d="M3 7v4h2.6L9 14V4L5.6 7zM11.6 6.4a3.6 3.6 0 0 1 0 5.2M13.7 4.3a6.6 6.6 0 0 1 0 9.4" />,
  muted: <path d="M3 7v4h2.6L9 14V4L5.6 7zM12 7l4 4m0-4-4 4" />,
  power: <path d="M9 2.8V9M5.2 5a5.6 5.6 0 1 0 7.6 0" />,
  refresh: <path d="M14.5 9A5.5 5.5 0 1 1 12.7 5M13 2.5V5.3h-2.8" />,
  help: <><circle cx="9" cy="9" r="6.5" /><path d="M7.2 7.2A1.9 1.9 0 0 1 9 5.8c1 0 1.9.7 1.9 1.7 0 1.3-1.9 1.4-1.9 2.6M9 12.4v.01" /></>,
  warning: <path d="M9 3 16 15H2zM9 7.5v3.4M9 13v.01" />,
  speed: <path d="M3.4 13.4a6.7 6.7 0 1 1 11.2 0M9 10.5l3-4" />,
  loop: <path d="M4 8V7a2.5 2.5 0 0 1 2.5-2.5H14m0 0L12 2.5m2 2-2 2M14 10v1a2.5 2.5 0 0 1-2.5 2.5H4m0 0 2 2m-2-2 2-2" />,
  replay: <><path d="M2.5 9a6.5 6.5 0 1 0 2.2-4.8L2.5 6" /><path d="M2.5 2.5V6H6" /><path d="M9 5.5v3.8l2.5 1.5" /></>,
  shield: <path d="M9 2.2 14.5 4.5v4.4c0 3.4-2.3 6.1-5.5 7-3.2-.9-5.5-3.6-5.5-7V4.5z" />,
  monitor: <><rect x="2.2" y="3" width="13.6" height="10" rx="1.5" /><path d="M6 15.8h6M9 13v2.8" /></>,
  stitch: <><path d="M2.8 5h4.7v8H2.8zM10.5 5h4.7v8h-4.7z" /><path d="M7.5 9h3" /></>,
  grip: <><circle cx="6.5" cy="4.5" r="1" fill="currentColor" stroke="none" /><circle cx="11.5" cy="4.5" r="1" fill="currentColor" stroke="none" /><circle cx="6.5" cy="9" r="1" fill="currentColor" stroke="none" /><circle cx="11.5" cy="9" r="1" fill="currentColor" stroke="none" /><circle cx="6.5" cy="13.5" r="1" fill="currentColor" stroke="none" /><circle cx="11.5" cy="13.5" r="1" fill="currentColor" stroke="none" /></>,
  external: <path d="M8 4H4.5A1.5 1.5 0 0 0 3 5.5v8A1.5 1.5 0 0 0 4.5 15h8a1.5 1.5 0 0 0 1.5-1.5V10M11 3h4v4M15 3 8.5 9.5" />,
} satisfies Record<string, ReactNode>;

export type IconName = keyof typeof ICONS;

export function Icon({ name, size = 18, solid = false }: { name: IconName; size?: number; solid?: boolean }) {
  return (
    <svg
      className={solid ? "i solid" : "i"}
      viewBox="0 0 18 18"
      style={{ width: size, height: size }}
      aria-hidden="true"
    >
      {ICONS[name]}
    </svg>
  );
}
