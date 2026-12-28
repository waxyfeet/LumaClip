// The files: for phones, for YouTube, and with every choice. What comes out stands on top.
import { useEffect, useState } from "react";
import { canExportAv1, rememberExportChoices } from "../../api";
import { Segmented, Switch } from "../../kit/controls";
import { config, useConfig } from "../../state/config";
import { createStore, useStore } from "../../state/store";
import type { ClipEdit, ClipRecord, OutputOptions } from "../../types";
import { keptMs, shapeOf } from "../../utils/edit";
import {
  exportCropSize,
  exportPictureSize,
  forPhones,
  H264_MAX_DIMENSION,
  limitAmong,
  ratioOf,
  resolutionChoices,
  smallerChoices,
} from "../../utils/exports";
import { clock, fineClock, formatBytes } from "../../utils/format";
import { pictureSize } from "../../utils/jobs";
import { ENCODED_AGAIN, encodesAgain, keptBeforeStart } from "../losses";
import { useOpen } from "../open";
import { makeTall, type Destination } from "./destination";

const USUAL: OutputOptions = { quality: "balanced", codec: "auto", max_height: null, max_fps: null };
const AS_RECORDED: OutputOptions = { ...USUAL, quality: "best" };

/** HDR stays HDR in "A file". Not remembered longer than the window lives. */
export const keepHdr = createStore(true);

/** What the job for a file is asked for. `keep_hdr` true: the picture as it was recorded. */
export function fileRequest(clip: ClipRecord, edit: ClipEdit, to: "shorts" | "youtube" | "file") {
  const kept = to === "youtube" || (to === "file" && clip.is_hdr && keepHdr.get());
  const cut = exportCropSize(clip.width, clip.height, ratioOf(shapeOf(edit)));
  const output =
    to === "shorts" ? forPhones(cut.height > cut.width) : kept ? AS_RECORDED : choicesFor(clip, edit);
  return { kind: "save_file" as const, clip_id: clip.id, edit, output, keep_hdr: kept };
}

/** The file gets another picture than the recording keeps when it is replaced. */
export function isOtherPicture(clip: ClipRecord, edit: ClipEdit, to: Destination): boolean {
  if (to === "discord") return false;
  const { keep_hdr, output } = fileRequest(clip, edit, to);
  const { quality, codec, max_height, max_fps } = USUAL;
  const isUsual =
    output.quality === quality && output.codec === codec && output.max_height === max_height && output.max_fps === max_fps;
  return !keep_hdr && (clip.is_hdr || !isUsual);
}

/** The remembered choices, without limits that this picture is below anyway. */
function choicesFor(clip: ClipRecord, edit: ClipEdit): OutputOptions {
  const kept = config.get()?.export_choices ?? USUAL;
  const ratio = ratioOf(shapeOf(edit));
  const { width, height } = exportCropSize(clip.width, clip.height, ratio);
  return {
    ...kept,
    max_height: limitAmong(kept.max_height, resolutionChoices(width, height, ratio).map((c) => c.maxHeight)),
    max_fps: limitAmong(kept.max_fps, smallerChoices([60, 30], clip.fps)),
  };
}

function Result({ size, say, children }: { size: string; say: string; children?: React.ReactNode }) {
  const { session } = useOpen();
  const plays = useStore(session.edit, (e) => fineClock(keptMs(e)));
  return (
    <>
      <p className="ed-big num">
        {size} <small>{say}</small>
      </p>
      <p className="soft">
        <span className="num">{plays}</span>
        {children}
      </p>
    </>
  );
}

const played = (clip: ClipRecord, speed: number, cap: number | null) =>
  Math.min(Math.round(clip.fps * Math.min(1, speed)), cap ?? Infinity);

const LONGEST_SHORT_MS = 180_000;

export function Shorts() {
  const open = useOpen();
  const { clip, session } = open;
  const edit = useStore(session.edit);
  const ratio = ratioOf(shapeOf(edit));
  const cut = exportCropSize(clip.width, clip.height, ratio);
  const out = forPhones(cut.height > cut.width);
  const size = exportPictureSize(cut.width, cut.height, out.max_height, ratio);
  return (
    <div className="ed-result">
      <Result size={`${size.width} x ${size.height}`} say={`${played(clip, edit.options.speed, out.max_fps)} fps`}>
        , plays on every phone{clip.is_hdr && ", in normal colours"}
      </Result>
      {size.width >= size.height ? (
        <>
          <p className="soft">These places want a tall picture.</p>
          <button type="button" className="btn" onClick={() => makeTall(open)}>
            Make it tall
          </button>
        </>
      ) : (
        <p className="soft">Drag the frame in the picture to choose what is seen.</p>
      )}
      {keptMs(edit) > LONGEST_SHORT_MS && (
        <p className="soft">YouTube takes Shorts of up to {clock(LONGEST_SHORT_MS)}.</p>
      )}
    </div>
  );
}

/** "about 62.0 MB": only known when the picture is copied as it is. */
const copiedSize = (clip: ClipRecord, edit: ClipEdit) =>
  `, about ${formatBytes((clip.file_size_bytes * (edit.end_ms - edit.start_ms)) / Math.max(1, clip.duration_ms))}`;

/** As recorded: for YouTube, and for a file that keeps HDR. */
function Recorded({ children }: { children?: React.ReactNode }) {
  const { clip, session } = useOpen();
  const edit = useStore(session.edit);
  const size = exportCropSize(clip.width, clip.height, ratioOf(shapeOf(edit)));
  const again = encodesAgain(edit, clip);
  return (
    <>
      <Result size={pictureSize(size.width, size.height)} say={`${played(clip, edit.options.speed, null)} fps${clip.is_hdr ? ", HDR" : ""}`}>
        {!again && copiedSize(clip, edit)}
      </Result>
      <p className="soft">
        {again ? ENCODED_AGAIN : "The picture is copied as it is, so nothing gets worse."} {keptBeforeStart(edit, clip)}
      </p>
      {children}
    </>
  );
}

export function YouTube() {
  const { clip } = useOpen();
  return (
    <div className="ed-result">
      <Recorded>
        {clip.is_hdr && <p className="soft">YouTube makes its own version for normal screens.</p>}
      </Recorded>
    </div>
  );
}

const QUALITIES = [
  { value: "smaller", label: "Smaller" },
  { value: "balanced", label: "Balanced" },
  { value: "best", label: "Best" },
] as const;

const FORMATS = [
  { value: "auto", label: "Auto" },
  { value: "h264", label: "H.264" },
  { value: "hevc", label: "HEVC" },
  { value: "av1", label: "AV1" },
] as const;

export function AFile() {
  const { clip } = useOpen();
  const hdr = useStore(keepHdr);
  const keep = clip.is_hdr && (
    <div className="ed-switchrow">
      <span>
        Keep HDR
        <small>{hdr ? "Only right on HDR screens" : "Normal colours, right on every screen"}</small>
      </span>
      <Switch label="Keep HDR" on={hdr} onChange={(on) => keepHdr.set(on)} />
    </div>
  );
  return (
    <div className="ed-result">
      {clip.is_hdr && hdr ? <Recorded>{keep}</Recorded> : <Choices>{keep}</Choices>}
    </div>
  );
}

function Choices({ children }: { children: React.ReactNode }) {
  const { clip, session } = useOpen();
  const edit = useStore(session.edit);
  // Drawn again when the remembered choices change.
  useConfig();
  const [av1, setAv1] = useState(false);
  useEffect(() => {
    let here = true;
    canExportAv1().then((can) => here && setAv1(can), console.warn);
    return () => {
      here = false;
    };
  }, []);
  const now = choicesFor(clip, edit);
  const ratio = ratioOf(shapeOf(edit));
  const cut = exportCropSize(clip.width, clip.height, ratio);
  const size = exportPictureSize(cut.width, cut.height, now.max_height, ratio);
  const choose = (part: Partial<OutputOptions>) => {
    const next = { ...now, ...part };
    // On screen at once; the program keeps it for the next time.
    config.set((c) => c && { ...c, export_choices: next });
    rememberExportChoices(next).catch(console.warn);
  };
  const tooLarge = Math.max(size.width, size.height) > H264_MAX_DIMENSION && now.codec !== "hevc" && now.codec !== "av1";
  const sizes = resolutionChoices(cut.width, cut.height, ratio);
  const rates = smallerChoices([60, 30], clip.fps);
  return (
    <>
      <Result size={pictureSize(size.width, size.height)} say={`${played(clip, edit.options.speed, now.max_fps)} fps`}>
        {clip.is_hdr && ", in normal colours"}
      </Result>
      {children}
      <Choice name="Quality">
        <Segmented label="Quality" options={QUALITIES} value={now.quality} onChange={(quality) => choose({ quality })} />
      </Choice>
      <Choice name="Format">
        <Segmented label="Format" options={FORMATS.filter((f) => av1 || f.value !== "av1")} value={now.codec} onChange={(codec) => choose({ codec })} />
      </Choice>
      {tooLarge && <p className="small soft">H.264 ends at {H264_MAX_DIMENSION} pixels: a picture this large goes out in {av1 ? "AV1" : "HEVC"}.</p>}
      {sizes.length > 0 && (
        <Choice name="Size">
          <Segmented
            label="Size"
            options={[{ value: 0, label: "Full" }, ...sizes.map((s) => ({ value: s.maxHeight, label: s.label }))]}
            value={now.max_height ?? 0}
            onChange={(h) => choose({ max_height: h || null })}
          />
        </Choice>
      )}
      {rates.length > 0 && (
        <Choice name="Frames per second">
          <Segmented
            label="Frames per second"
            options={[{ value: 0, label: String(clip.fps) }, ...rates.map((r) => ({ value: r, label: String(r) }))]}
            value={now.max_fps ?? 0}
            onChange={(f) => choose({ max_fps: f || null })}
          />
        </Choice>
      )}
    </>
  );
}

function Choice({ name, children }: { name: string; children: React.ReactNode }) {
  return (
    <div className="ed-choice">
      <span className="small soft" aria-hidden="true">
        {name}
      </span>
      {children}
    </div>
  );
}
