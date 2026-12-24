import type { RecorderHealth } from "../types";
import { lampPicture } from "../utils/lamp";

const AROUND = 2 * Math.PI * 9;

function Ring({ part, color }: { part: number; color: string }) {
  return (
    <circle
      cx="13"
      cy="13"
      r="9"
      fill="none"
      stroke={color}
      strokeWidth="2.8"
      strokeDasharray={`${AROUND * part} ${AROUND}`}
      transform="rotate(-90 13 13)"
    />
  );
}

/**
 * The status light: LumaClip's own icon. The ring is as full as what a save would hold,
 * the disc is lit while pictures arrive. Next to it always stands `health.title`.
 */
export function Lamp({ health, size = 26 }: { health: RecorderHealth; size?: number }) {
  const { shape, fill } = lampPicture(health);
  return (
    <svg className="lamp" viewBox="0 0 26 26" width={size} height={size} aria-hidden="true">
      {shape === "stop" ? (
        <>
          <rect x="3" y="3" width="20" height="20" rx="5" fill="var(--bad)" />
          <path d="m9 9 8 8m0-8-8 8" stroke="#160403" strokeWidth="2.6" strokeLinecap="round" />
        </>
      ) : shape === "part" ? (
        <>
          <Ring part={0.8} color="var(--ink)" />
          <path
            d="M13 8.4v5.2M13 17.2v.01"
            stroke="var(--ink)"
            strokeWidth="2.7"
            strokeLinecap="round"
          />
        </>
      ) : (
        <>
          <Ring part={1} color="var(--unlit)" />
          {shape !== "wait" && (
            <>
              <Ring part={fill} color="var(--live)" />
              <circle cx="13" cy="13" r="4.3" fill={shape === "on" ? "var(--live)" : "var(--unlit)"} />
            </>
          )}
        </>
      )}
    </svg>
  );
}
