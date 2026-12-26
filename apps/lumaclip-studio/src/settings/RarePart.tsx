import { useEffect, useState } from "react";
import { checkFfmpeg, pickFfmpeg, pickFolder, saveProblemReport } from "../api";
import { Switch } from "../kit/controls";
import { useHardware } from "../state/config";
import { sentence } from "../state/toasts";
import type { FfmpegStatus } from "../types";
import {
  SOUND_KBPS,
  chosenScreen,
  encoderModeOf,
  replayFileBytes,
  replayMemoryBytes,
  roughSize,
  soundKbps,
} from "../utils/recording";
import { exeEntryFileName as fileName, normalizeExeEntry } from "../utils/settings";
import { Choice, PathField, pathProblem } from "./controls";
import { useScreens } from "./devices";
import { useField, useForm } from "./form";
import { Part, Row } from "./Row";

export function RarePart({ onShowStart }: { onShowStart: () => void }) {
  const { draft, change } = useForm();
  const { card } = useHardware();
  const { video } = draft;
  const isSharp = encoderModeOf(video) === "quality";
  const [tenBit, setTenBit] = useField((c) => c.video.ten_bit_sdr, (d, on: boolean) => (d.video.ten_bit_sdr = on));
  const [two, setTwo] = useField(
    (c) => c.video.dual_nvenc_split_frame,
    (d, on: boolean) => (d.video.dual_nvenc_split_frame = on)
  );
  // The setting says what is left out.
  const [still, setStill] = useField(
    (c) => !c.video.zero_cuda_contention,
    (d, on: boolean) => (d.video.zero_cuda_contention = !on)
  );
  const [av1Copies, setAv1Copies] = useField(
    (c) => c.upload.default_discord_use_av1,
    (d, on: boolean) => (d.upload.default_discord_use_av1 = on)
  );
  const [original, setOriginal] = useField(
    (c) => c.screenshots?.keep_hdr_original ?? true,
    (d, on: boolean) => (d.screenshots = { ...d.screenshots, keep_hdr_original: on })
  );

  return (
    <Part id="rare">
      <FormatRow />
      <ReplayPlaceRow />
      <Row
        id="capture"
        note={
          video.capture_mode === "dxgi_monitor"
            ? "Records everything on the screen, messages that pop up too"
            : "Records only the game, whatever lies beside it or on top of it"
        }
      >
        <Choice
          label="Capture"
          value={video.capture_mode}
          onChange={(mode) => change((d) => (d.video.capture_mode = mode))}
          options={[
            { value: "wgc_game_window", name: "The game's own window", note: "Nothing else is ever in the picture" },
            { value: "dxgi_monitor", name: "The whole screen", note: "For a game that stays black in your clips" },
          ]}
        />
      </Row>
      <Row id="ten-bit">
        <Switch label="10 bit for games without HDR" on={tenBit} onChange={setTenBit} />
      </Row>
      <Row
        id="two-encoders"
        note={
          card && !card.supports_split_frame
            ? "Your card has only one, so this changes nothing"
            : isSharp
              ? "Both work on every picture from 1440p up"
              : "Both work only where one cannot keep up, as at 2160p and 120 fps"
        }
      >
        <Switch label="Two encoders at once" on={two} onChange={setTwo} />
      </Row>
      <Row
        id="still-areas"
        note={
          isSharp
            ? "A little sharper in slow scenes, for more work on the part of the card that games use"
            : 'Counts only together with "Keep the recording sharp"'
        }
      >
        <Switch label="Sharper still areas" on={still} onChange={setStill} />
      </Row>
      <Row id="sound-quality" note="For each sound track. The picture takes far more room than this">
        <Choice
          label="Sound quality"
          value={soundKbps(draft.audio.aac_bitrate_kbps)}
          onChange={(kbps) => change((d) => (d.audio.aac_bitrate_kbps = kbps))}
          options={SOUND_KBPS.map((kbps) => ({
            value: kbps,
            name: `${kbps} kbps`,
            note: kbps === 192 ? "As good as Windows can make it" : undefined,
          }))}
        />
      </Row>
      <Row
        id="discord-av1"
        note="Sharper at the same size, but some phones and older computers cannot play it"
      >
        <Switch label="Copies for Discord in AV1" on={av1Copies} onChange={setAv1Copies} />
      </Row>
      <Row id="hdr-original" note="A second file (.jxr) next to each screenshot of an HDR game, with all of its light">
        <Switch label="Keep the HDR original of screenshots" on={original} onChange={setOriginal} />
      </Row>
      <FfmpegRow />
      <ReportRow />
      <Row id="first-start">
        <button type="button" className="set-value" onClick={onShowStart}>
          Show it
        </button>
      </Row>
    </Part>
  );
}

function FormatRow() {
  const { draft, change } = useForm();
  const { card } = useHardware();
  const { codec } = draft.video;
  const noAv1 = card !== null && !card.supports_av1_10bit;
  return (
    <Row
      id="format"
      note={codec === "av110_bit" ? "The smallest files for the same picture" : "Files are up to 30 % larger than in AV1"}
      warning={codec === "av110_bit" && noAv1 ? "This card cannot record AV1, so LumaClip records HEVC" : undefined}
    >
      <Choice
        label="Video format"
        value={codec}
        onChange={(chosen) => change((d) => (d.video.codec = chosen))}
        options={[
          {
            value: "av110_bit",
            name: "AV1",
            note: noAv1 ? "Needs an RTX 40 or newer" : "The smallest files for the same picture",
            disabled: noAv1,
          },
          { value: "hevc10_bit", name: "HEVC", note: "For video programs that cannot open AV1. Up to 30 % larger" },
        ]}
      />
    </Row>
  );
}

function ReplayPlaceRow() {
  const { draft, change } = useForm();
  const { buffer, video } = draft;
  const screen = chosenScreen(video, useScreens() ?? []);
  const onDisk = buffer.storage_mode === "disk_circular";
  const file = roughSize(replayFileBytes(draft));
  const memory = roughSize(replayMemoryBytes(draft, screen?.height ?? null));
  return (
    <Row
      id="replay-place"
      note={
        onDisk
          ? `In a file of ${file}, made when recording starts. Memory holds only the last few seconds`
          : `Takes up to ${memory} of memory. The disk is only written to when you save`
      }
      warning={onDisk ? pathProblem(buffer.ring_dir ?? "", true) : undefined}
      below={
        onDisk && (
          <div className="row">
            <span className="small soft">In this folder</span>
            <PathField
              label="Folder for the replay"
              value={buffer.ring_dir ?? ""}
              empty="LumaClip's own"
              onChange={(path) => change((d) => (d.buffer.ring_dir = path || null))}
              pick={() => pickFolder("Choose the folder for the replay")}
            />
          </div>
        )
      }
    >
      <Choice
        label="Where the replay waits"
        value={buffer.storage_mode}
        onChange={(mode) => change((d) => (d.buffer.storage_mode = mode))}
        options={[
          { value: "disk_circular", name: "On the disk", note: `A file of ${file}` },
          { value: "ram_only", name: "In memory", note: `Up to ${memory}, and less work for the disk` },
        ]}
      />
    </Row>
  );
}

const TYPING_MS = 250;

/** Whether two paths name the same file. */
const isSameFile = (a: string, b: string) => normalizeExeEntry(a) === normalizeExeEntry(b);

function FfmpegRow() {
  const { draft, change } = useForm();
  const typed = draft.ffmpeg_path ?? "";
  const problem = pathProblem(typed, true);
  // Kept with the path it is about: an answer about an older one says nothing now.
  const [answer, setAnswer] = useState<{ about: string; status: FfmpegStatus } | null>(null);
  useEffect(() => {
    let gone = false;
    const timer = window.setTimeout(
      () =>
        // Empty and not left out: without a path the host looks at the one that is saved.
        void checkFfmpeg(typed.trim())
          .then((status) => !gone && setAnswer({ about: typed, status }))
          .catch(console.error),
      TYPING_MS
    );
    return () => {
      gone = true;
      window.clearTimeout(timer);
    };
  }, [typed]);

  const status = answer?.about === typed ? answer.status : null;
  const isElsewhere = status?.path && typed.trim() && !isSameFile(status.path, typed.trim());
  const version = status?.version ? `Version ${status.version}` : "Found";
  return (
    <Row
      id="ffmpeg"
      note={
        status?.found && !isElsewhere
          ? `${version}, ${typed.trim() ? "the one you chose" : "the one that came with LumaClip, or else the one Windows finds"}`
          : undefined
      }
      warning={
        problem ??
        (status && !status.found
          ? "Not found. Clips are saved all the same, but copies, small pictures and sound tracks need it. The LumaClip installer brings it along"
          : isElsewhere
            ? `Not found there, so LumaClip uses ${status?.path}`
            : undefined)
      }
      below={
        <PathField
          label="FFmpeg"
          value={typed}
          empty="The one that came with LumaClip"
          onChange={(path) => change((d) => (d.ffmpeg_path = path || null))}
          pick={pickFfmpeg}
        />
      }
    />
  );
}

function ReportRow() {
  const [busy, setBusy] = useState(false);
  const [said, setSaid] = useState<string | null>(null);
  const saveIt = async () => {
    setBusy(true);
    try {
      // The program shows the file in its folder by itself.
      setSaid(`Saved as ${fileName(await saveProblemReport())}. Its folder is open now`);
    } catch (e) {
      setSaid(`The report was not saved: ${sentence(e)}`);
    } finally {
      setBusy(false);
    }
  };
  return (
    <Row id="report" note={said ?? undefined}>
      <button type="button" className="set-value" disabled={busy} onClick={() => void saveIt()}>
        {busy ? "Saving" : "Save the report"}
      </button>
    </Row>
  );
}
