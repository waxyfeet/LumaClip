// What stands below a sentence while one of its parts is open.
import { useRef, useState, type ReactNode } from "react";
import { pickClipsFolder, playSound } from "../api";
import { Switch } from "../kit/controls";
import { Icon } from "../kit/icons";
import { useHardware } from "../state/config";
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
  evaluateRamBudget,
  lengthName,
  ramPresetOptions,
  ramStepDownNotice,
  recordingBitrateLimitMbps,
  recordingHeight,
  replayFileBytes,
  roughSize,
  safeRamDurationFor,
  switchReplayStorageMode,
} from "../utils/recording";
import type { PartId } from "./sentences";

interface Line<T> {
  value: T;
  name: string;
  /** What it costs or means, at the right. */
  worth?: string;
  disabled?: boolean;
  title?: string;
}

interface LinesProps<T> {
  label: string;
  lines: readonly Line<T>[];
  value: T;
  onChange: (value: T) => void;
  disabled?: boolean;
  note?: ReactNode;
  advisory?: ReactNode;
}

/** One of several, each with what it means. */
function Lines<T extends string | number | boolean | null>({
  label,
  lines,
  value,
  onChange,
  disabled,
  note,
  advisory,
}: LinesProps<T>) {
  return (
    <>
      <div role="group" aria-label={label}>
        {lines.map((line) => (
          <button
            key={String(line.value)}
            type="button"
            className="fs-line"
            aria-pressed={line.value === value}
            disabled={disabled || line.disabled}
            title={line.title}
            onClick={() => onChange(line.value)}
          >
            <span className="cut">{line.name}</span>
            {line.worth && <span className="num">{line.worth}</span>}
          </button>
        ))}
      </div>
      {note && <p className="small soft">{note}</p>}
      {advisory && (
        <p className="set-advisory" role="status">
          <Icon name="warning" size={15} />
          <span>{advisory}</span>
        </p>
      )}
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

/** Approximate unstarred clip count for a storage cap in GiB. */
export function storageCapClipsText(gb: number, clipBytes: number): string {
  return `~${Math.floor((gb * 1024 ** 3) / clipBytes).toLocaleString("en")} clips`;
}

/** Footnote explaining how storage cap clip estimates are calculated. */
export function storageCapFootnote(secs: number): string {
  const length = lengthName(secs);
  const estimate = /^\d+ (minute|second)s?$/.test(length)
    ? `Estimated for ${length.replace(/^(\d+) (minute|second)s?$/, "$1-$2")} clips`
    : `Estimated with clips of ${length}`;
  return `${estimate} (calm scenes fit more). A clip with a star is never touched and does not count.`;
}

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
  const { card } = useHardware();
  const { video, audio, buffer, privacy } = draft;
  const secs = buffer.replay_duration_secs;
  const onDisk = buffer.storage_mode === "disk_circular";
  const height = recordingHeight(video, screenHeight);
  const totalRamBytes = card?.total_ram_bytes ?? 0;
  const rememberedDiskSecs = useRef<number | null>(null);
  const [stepDownNotice, setStepDownNotice] = useState<{ text: string; showsOn: PartId[] } | null>(null);
  const ramBudget = evaluateRamBudget(draft, secs, screenHeight, totalRamBytes);
  const ramAdvisory = !onDisk ? (ramBudget.hardCapNotice ?? ramBudget.softWarning) : null;
  const visibleStepDown =
    !onDisk && stepDownNotice && stepDownNotice.showsOn.includes(part) ? stepDownNotice.text : null;
  const combinedAdvisory = [visibleStepDown, ramAdvisory].filter(Boolean).join(" ") || undefined;

  const changeVideo = (mutate: (v: AppConfig["video"]) => void) => {
    if (!onDisk) {
      const preview = structuredClone(draft);
      mutate(preview.video);
      const step = safeRamDurationFor(preview, preview.buffer.replay_duration_secs, screenHeight, totalRamBytes);
      setStepDownNotice(
        step.steppedDown
          ? {
              text: ramStepDownNotice(
                preview.buffer.replay_duration_secs,
                step.secs,
                totalRamBytes,
                step.noneFit,
                step.effectiveMaxSecs
              ),
              showsOn: [part, "length"],
            }
          : null
      );
    } else {
      setStepDownNotice(null);
    }
    change((d) => {
      mutate(d.video);
      if (d.buffer.storage_mode === "ram_only") {
        const step = safeRamDurationFor(d, d.buffer.replay_duration_secs, screenHeight, totalRamBytes);
        if (step.steppedDown) d.buffer.replay_duration_secs = step.secs;
      }
    });
  };

  /** The most that is written in this time, with another video setting than the chosen one. */
  const bytes = (seconds: number, other: Partial<AppConfig["video"]> = {}) => {
    const like = { ...video, ...other };
    return bytesAtMbps(recordingBitrateLimitMbps(like, recordingHeight(like, screenHeight)), seconds);
  };
  const aMinute = (other: Partial<AppConfig["video"]>) => `${roughSize(bytes(60, other))} a minute`;

  switch (part) {
    case "length":
      if (!onDisk) {
        const presets = ramPresetOptions(draft, screenHeight, totalRamBytes);
        return (
          <Lines
            label="How much is kept"
            value={secs}
            onChange={(chosen) => {
              setStepDownNotice(null);
              change((d) => (d.buffer.replay_duration_secs = chosen));
            }}
            lines={presets.map((preset) => ({
              value: preset.secs,
              name: lengthName(preset.secs),
              disabled: preset.disabled,
              title: preset.reason ?? undefined,
              worth:
                preset.reason ??
                `${roughSize(preset.maxBytes)} (typically ~${roughSize(preset.typicalBytes)})`,
            }))}
            note={
              totalRamBytes > 0
                ? `In memory, capped at 2 minutes. Up to ${roughSize(ramBudget.estimatedMaxBytes)} of your ${roughSize(totalRamBytes)} memory.`
                : "In memory, capped at 2 minutes. Longer replays can be kept on the disk."
            }
            advisory={combinedAdvisory}
          />
        );
      }
      return (
        <Lines
          label="How much is kept"
          value={secs}
          onChange={(chosen) => change((d) => (d.buffer.replay_duration_secs = chosen))}
          lines={withOwn(LENGTHS_SECS, secs).map((s) => ({ value: s, name: lengthName(s), worth: roughSize(bytes(s)) }))}
          note="The size is the most a clip of all of it can have. Longer is safe: you choose later how much of it to send."
        />
      );
    case "place": {
      const file = roughSize(replayFileBytes(draft));
      const memory = roughSize(ramBudget.estimatedMaxBytes);
      const typical = roughSize(ramBudget.estimatedTypicalBytes);
      return (
        <Lines
          label="Where the replay waits"
          value={buffer.storage_mode}
          onChange={(mode) => {
            const result = switchReplayStorageMode({
              fromMode: buffer.storage_mode,
              toMode: mode,
              currentDurationSecs: secs,
              rememberedDiskDurationSecs: rememberedDiskSecs.current,
              config: draft,
              screenHeight,
              totalRamBytes,
            });
            rememberedDiskSecs.current = result.rememberedDiskDurationSecs;
            setStepDownNotice(result.notice ? { text: result.notice, showsOn: ["place", "length"] } : null);
            change((d) => {
              d.buffer.storage_mode = result.nextMode;
              d.buffer.replay_duration_secs = result.nextDurationSecs;
            });
          }}
          lines={[
            { value: "disk_circular", name: "On the disk", worth: `a file of ${file}` },
            {
              value: "ram_only",
              name: "In memory",
              worth:
                totalRamBytes > 0
                  ? `up to ${memory} of ${roughSize(totalRamBytes)}`
                  : `up to ${memory}`,
            },
          ]}
          note={
            onDisk
              ? `Made when recording starts. Memory holds only the last few seconds.`
              : totalRamBytes > 0
                ? `Takes up to ${memory} of your ${roughSize(totalRamBytes)} memory (typically ~${typical}). Nothing is written to disk until you save.`
                : `Takes up to ${memory} of memory (typically ~${typical}). Nothing is written to disk until you save.`
          }
          advisory={combinedAdvisory}
        />
      );
    }
    case "size":
      return (
        <Lines
          label="Picture size"
          value={video.resolution}
          onChange={(size) => changeVideo((v) => (v.resolution = size))}
          lines={PICTURE_SIZES.map(({ value, name }) => ({ value, name, worth: aMinute({ resolution: value }) }))}
          note="The game's own size costs the least, because nothing is scaled."
          advisory={visibleStepDown ?? undefined}
        />
      );
    case "fps":
      return (
        <Lines
          label="Frames per second"
          value={video.fps}
          onChange={(fps) => changeVideo((v) => (v.fps = fps))}
          lines={withOwn(FRAME_RATES, video.fps).map((fps) => ({ value: fps, name: `${fps} fps`, worth: aMinute({ fps }) }))}
          note="More than 60 is for slow motion. Discord and most other places show 60."
          advisory={visibleStepDown ?? undefined}
        />
      );
    case "quality":
      return (
        <Lines
          label="Quality"
          value={video.quality_tier}
          onChange={(tier) => changeVideo((v) => (v.quality_tier = tier))}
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
          advisory={visibleStepDown ?? undefined}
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
              worth: storageCapClipsText(gb, bytes(secs)),
            }))
            .concat({ value: 0, name: "No limit", worth: "until the drive is full" })}
          note={outlook && outlook.over_count > 0 ? `${limitText(outlook)}.` : storageCapFootnote(secs)}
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
            { value: true, name: "Keep them out of my clips" },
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
