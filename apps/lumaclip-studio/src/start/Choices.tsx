// What stands below a sentence while one of its parts is open.
import type { ReactNode } from "react";
import { pickClipsFolder, playSound } from "../api";
import { Switch } from "../kit/controls";
import { Icon } from "../kit/icons";
import { toastError } from "../state/toasts";
import { useForm } from "../settings/form";
import { namesOf } from "../settings/RecordingPart";
import { limitText } from "../settings/words";
import type { AppConfig, AudioDeviceInfo, StorageOutlook } from "../types";
import {
  FRAME_RATES,
  LENGTHS_SECS,
  PICTURE_SIZES,
  QUALITY_STEPS,
  bytesAtMbps,
  lengthName,
  recordingBitrateLimitMbps,
  recordingHeight,
  roughSize,
} from "../utils/recording";
import type { PartId } from "./sentences";

interface Line<T> {
  value: T;
  name: string;
  /** What it costs or means, at the right. */
  worth?: string;
}

interface LinesProps<T> {
  label: string;
  lines: readonly Line<T>[];
  value: T;
  onChange: (value: T) => void;
  disabled?: boolean;
  note?: ReactNode;
}

/** One of several, each with what it means. */
function Lines<T extends string | number | boolean | null>({ label, lines, value, onChange, disabled, note }: LinesProps<T>) {
  return (
    <>
      <div role="group" aria-label={label}>
        {lines.map((line) => (
          <button
            key={String(line.value)}
            type="button"
            className="fs-line"
            aria-pressed={line.value === value}
            disabled={disabled}
            onClick={() => onChange(line.value)}
          >
            <span className="cut">{line.name}</span>
            {line.worth && <span className="num">{line.worth}</span>}
          </button>
        ))}
      </div>
      {note && <p className="small soft">{note}</p>}
    </>
  );
}

function Toggle({ name, on, onChange, children }: { name: string; on: boolean; onChange: (on: boolean) => void; children?: ReactNode }) {
  return (
    <div className="fs-line">
      <span className="grow">{name}</span>
      {children}
      <Switch label={name} on={on} onChange={onChange} />
    </div>
  );
}

/** A number that was set in Settings stands among the usual ones. */
const withOwn = (usual: readonly number[], own: number): number[] =>
  usual.includes(own) ? [...usual] : [...usual, own].sort((a, b) => a - b);

interface ChoicesProps {
  part: PartId;
  /** Lines of the screen that is recorded; null while it is not known. */
  screenHeight: number | null;
  microphones: readonly AudioDeviceInfo[];
  /** What the limit means for the clips there are; null while it is being worked out. */
  outlook: StorageOutlook | null;
}

export function Choices({ part, screenHeight, microphones, outlook }: ChoicesProps) {
  const { draft, change, autostart } = useForm();
  const { video, audio, buffer, privacy } = draft;
  const secs = buffer.replay_duration_secs;
  const height = recordingHeight(video, screenHeight);
  /** The most that is written in this time, with another video setting than the chosen one. */
  const bytes = (seconds: number, other: Partial<AppConfig["video"]> = {}) => {
    const like = { ...video, ...other };
    return bytesAtMbps(recordingBitrateLimitMbps(like, recordingHeight(like, screenHeight)), seconds);
  };
  const aMinute = (other: Partial<AppConfig["video"]>) => `${roughSize(bytes(60, other))} a minute`;

  switch (part) {
    case "length":
      return (
        <Lines
          label="How much is kept"
          value={secs}
          onChange={(chosen) => change((d) => (d.buffer.replay_duration_secs = chosen))}
          lines={withOwn(LENGTHS_SECS, secs).map((s) => ({ value: s, name: lengthName(s), worth: roughSize(bytes(s)) }))}
          note="The size is the most a clip of all of it can have. Longer is safe: you choose later how much of it to send."
        />
      );
    case "size":
      return (
        <Lines
          label="Picture size"
          value={video.resolution}
          onChange={(size) => change((d) => (d.video.resolution = size))}
          lines={PICTURE_SIZES.map(({ value, name }) => ({ value, name, worth: aMinute({ resolution: value }) }))}
          note="The game's own size costs the least, because nothing is scaled."
        />
      );
    case "fps":
      return (
        <Lines
          label="Frames per second"
          value={video.fps}
          onChange={(fps) => change((d) => (d.video.fps = fps))}
          lines={withOwn(FRAME_RATES, video.fps).map((fps) => ({ value: fps, name: `${fps} fps`, worth: aMinute({ fps }) }))}
          note="More than 60 is for slow motion. Discord and most other places show 60."
        />
      );
    case "quality":
      return (
        <Lines
          label="Quality"
          value={video.quality_tier}
          onChange={(tier) => change((d) => (d.video.quality_tier = tier))}
          lines={[
            ...QUALITY_STEPS.map(({ tier, name }) => ({
              value: tier as AppConfig["video"]["quality_tier"],
              name,
              worth: aMinute({ quality_tier: tier }),
            })),
            ...(video.quality_tier === "custom"
              ? [{ value: "custom" as const, name: "My own numbers", worth: aMinute({}) }]
              : []),
          ]}
          note={`The most it can be at ${height}p and ${video.fps} fps. Calm scenes take less.`}
        />
      );
    case "sound":
      return (
        <>
          <Toggle name="The game" on={audio.capture_game_track} onChange={(on) => change((d) => (d.audio.capture_game_track = on))} />
          <Toggle
            name={`Voice chat: ${namesOf(audio.voice_app_executables) || "no program"}`}
            on={audio.capture_voice_track}
            onChange={(on) => change((d) => (d.audio.capture_voice_track = on))}
          />
          <Toggle name="My microphone" on={audio.capture_mic_track} onChange={(on) => change((d) => (d.audio.capture_mic_track = on))} />
          <Toggle
            name="All other sound, like music and the browser"
            on={audio.capture_other_desktop_track}
            onChange={(on) => change((d) => (d.audio.capture_other_desktop_track = on))}
          />
          <p className="small soft">
            Each one can still be switched off later, clip by clip. All other sound is everything except the game: your
            friends' voices and LumaClip's own sounds too.
          </p>
        </>
      );
    case "microphone":
      return (
        <Lines
          label="My microphone"
          value={audio.mic_device_id || null}
          onChange={(id) => change((d) => (d.audio.mic_device_id = id))}
          lines={[
            { value: null, name: "The one Windows uses", worth: microphones.find((m) => m.is_default)?.name },
            ...microphones.map((m) => ({ value: m.id, name: m.name })),
          ]}
          note="Say something when you press the key below: the test tells you whether you were heard."
        />
      );
    case "folder":
      return <Folder freeBytes={outlook?.drive_free_bytes ?? null} />;
    case "limit":
      return (
        <Lines
          label="Room for clips"
          value={buffer.max_unstarred_storage_gb}
          onChange={(gb) => change((d) => (d.buffer.max_unstarred_storage_gb = gb))}
          lines={withOwn([25, 50, 100, 200, 500], buffer.max_unstarred_storage_gb || 50)
            .map((gb) => ({
              value: gb,
              name: `${gb.toLocaleString("en")} GB`,
              worth: `${Math.floor((gb * 1024 ** 3) / bytes(secs)).toLocaleString("en")} clips or more`,
            }))
            .concat({ value: 0, name: "No limit", worth: "until the drive is full" })}
          note={
            outlook && outlook.over_count > 0
              ? `${limitText(outlook)}.`
              : `Counted with clips of ${lengthName(secs)}. A clip with a star is never touched and does not count.`
          }
        />
      );
    case "desktop":
      return (
        <Lines
          label="What is recorded"
          value={video.allow_desktop_recording}
          onChange={(on) => change((d) => (d.video.allow_desktop_recording = on))}
          lines={[
            { value: false, name: "Games only" },
            { value: true, name: "Games, and the desktop when no game runs" },
          ]}
          note="For the test below LumaClip records your screen for a moment, whatever you choose here."
        />
      );
    case "private":
      return (
        <Lines
          label="Private windows"
          value={privacy.enabled}
          onChange={(on) => change((d) => (d.privacy.enabled = on))}
          lines={[
            { value: true, name: "Leave the picture out while one is in front" },
            { value: false, name: "Treat them like all others" },
          ]}
          note={`On the list: ${namesOf(privacy.blocked_executables, 6)}, and private browser windows. In Settings you can add any program.`}
        />
      );
    case "autostart":
      return (
        <Lines
          label="Start with Windows"
          value={draft.start_with_windows && !autostart?.blocked_by_windows}
          disabled={autostart?.blocked_by_windows}
          onChange={(on) => change((d) => (d.start_with_windows = on))}
          lines={[
            { value: true, name: "With Windows", worth: "quietly, in the tray" },
            { value: false, name: "Only when I open it" },
          ]}
          note={
            autostart?.blocked_by_windows
              ? "It is switched off in Task Manager. Only you can switch it on again, there: Startup apps, LumaClip, Enable."
              : undefined
          }
        />
      );
    case "tell":
      return (
        <>
          <Toggle name="A sound when a clip is safe" on={draft.sounds.enabled} onChange={(on) => change((d) => (d.sounds.enabled = on))}>
            <button
              type="button"
              className="set-value"
              onClick={() => void playSound("saved", draft.sounds.volume).catch((e) => toastError("No sound could be played", e))}
            >
              <Icon name="volume" size={16} />
              Listen
            </button>
          </Toggle>
          <Toggle name="A notice from Windows" on={draft.show_save_toast} onChange={(on) => change((d) => (d.show_save_toast = on))} />
        </>
      );
  }
}

/** Chosen in Windows' own dialog and not typed: it counts at once, and half a path would be made. */
function Folder({ freeBytes }: { freeBytes: number | null }) {
  const { change } = useForm();
  const choose = async () => {
    try {
      const path = await pickClipsFolder();
      if (path) change((d) => (d.buffer.clips_dir = path));
    } catch (e) {
      toastError("No folder could be chosen", e);
    }
  };
  return (
    <div className="row">
      <button type="button" className="set-value" onClick={() => void choose()}>
        <Icon name="folder" size={16} />
        Choose another folder
      </button>
      {freeBytes !== null && <span className="small soft">{roughSize(freeBytes)} free there</span>}
    </div>
  );
}
