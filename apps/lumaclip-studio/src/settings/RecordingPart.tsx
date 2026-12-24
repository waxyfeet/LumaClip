import { useState } from "react";
import { Switch } from "../kit/controls";
import { keyCap } from "../kit/keys";
import { useHardware } from "../state/config";
import type { AppConfig, MonitorInfo } from "../types";
import {
  ENCODER_MODES,
  FRAME_RATES,
  LENGTHS_SECS,
  MAX_CUSTOM_BITRATE_MBPS,
  MAX_CUSTOM_CQ,
  MAX_REPLAY_DURATION_SECS,
  MIN_CUSTOM_BITRATE_MBPS,
  MIN_CUSTOM_CQ,
  MIN_REPLAY_DURATION_SECS,
  PICTURE_SIZES,
  QUALITY_STEPS,
  bytesAtMbps,
  chosenScreen,
  encoderModeOf,
  lengthName,
  recordingBitrateLimitMbps,
  recordingHeight,
  roughSize,
} from "../utils/recording";
import { exeEntriesOverlap, isExePathEntry, exeEntryFileName, programName } from "../utils/settings";
import { Choice, NumberBox, type Option } from "./controls";
import { nameBefore, useScreens } from "./devices";
import { useField, useForm } from "./form";
import { OwnNumber } from "./OwnNumber";
import { ProgramList } from "./ProgramList";
import { Part, Row } from "./Row";
import { listed } from "./words";

/** "Discord, TeamSpeak and 3 more" */
export function namesOf(entries: readonly string[], atMost = 4): string {
  const names = entries.map((e) => (isExePathEntry(e) ? exeEntryFileName(e) : programName(e)));
  return names.length <= atMost
    ? listed(names)
    : `${names.slice(0, atMost - 1).join(", ")} and ${names.length - atMost + 1} more`;
}

export function RecordingPart() {
  const { draft, change, autostart } = useForm();
  const { video } = draft;
  const screens = useScreens();
  const screen = chosenScreen(video, screens ?? []);
  const height = recordingHeight(video, screen?.height ?? null);
  const most = (secs: number, tier = video.quality_tier) =>
    roughSize(bytesAtMbps(recordingBitrateLimitMbps(video, height, tier), secs));

  const [replay, setReplay] = useField((c) => c.replay_enabled, (d, on: boolean) => (d.replay_enabled = on));
  const [mode, setMode] = useField(
    (c) => encoderModeOf(c.video),
    (d, m: "performance" | "quality") => (d.video.encoder_mode = m)
  );
  const [pointer, setPointer] = useField((c) => c.video.capture_cursor, (d, on: boolean) => (d.video.capture_cursor = on));
  const [desktop, setDesktop] = useField(
    (c) => c.video.allow_desktop_recording,
    (d, on: boolean) => (d.video.allow_desktop_recording = on)
  );
  const always = video.forced_game_executables ?? [];
  const [isListOpen, setListOpen] = useState(false);

  return (
    <Part id="recording">
      <Row id="instant-replay" note={replay ? undefined : "Off: nothing is kept, and there is nothing to save after a good moment"}>
        <Switch label="Instant Replay" on={replay} onChange={setReplay} />
      </Row>
      <Row id="keep-ready" note={`How far back ${keyCap(draft.hotkeys.save_replay)} reaches`}>
        <OwnNumber
          label="Keep ready"
          value={draft.buffer.replay_duration_secs}
          onChange={(secs) => change((d) => (d.buffer.replay_duration_secs = secs))}
          options={LENGTHS_SECS.map((secs) => ({ value: secs, name: lengthName(secs), note: `Up to ${most(secs)}` }))}
          another={{
            name: "Another length",
            min: MIN_REPLAY_DURATION_SECS,
            max: MAX_REPLAY_DURATION_SECS,
            unit: "seconds",
          }}
          format={lengthName}
        />
      </Row>
      <Row id="picture-size">
        <Choice
          label="Picture size"
          value={video.resolution}
          onChange={(size) => change((d) => (d.video.resolution = size))}
          options={PICTURE_SIZES.map(({ value, name }) => ({
            value,
            name,
            note:
              value === "native"
                ? "Costs the least, because nothing is scaled"
                : screen && recordingHeight({ resolution: value }, null) > screen.height
                  ? `Your screen has ${screen.height} lines, so this changes nothing`
                  : undefined,
          }))}
        />
      </Row>
      <Row id="fps">
        <Choice
          label="Frames per second"
          value={video.fps}
          onChange={(fps) => change((d) => (d.video.fps = fps))}
          options={FRAME_RATES.map((fps) => ({
            value: fps,
            name: String(fps),
            note: fps > 60 ? "For slow motion. Files grow by up to half" : undefined,
          }))}
        />
      </Row>
      <Row
        id="quality"
        note={`Up to ${most(60)} a minute at ${height}p and ${video.fps} fps. Calm scenes take less`}
        below={video.quality_tier === "custom" && <OwnQuality height={height} />}
      >
        <Choice
          label="Quality"
          value={video.quality_tier}
          onChange={(tier) => change((d) => (d.video.quality_tier = tier))}
          options={[
            ...QUALITY_STEPS.map((step) => ({
              value: step.tier as AppConfig["video"]["quality_tier"],
              name: step.name,
              note: `Up to ${most(60, step.tier)} a minute`,
            })),
            { value: "custom", name: "My own numbers" },
          ]}
        />
      </Row>
      <Row id="busy-card" note={ENCODER_MODES.find((m) => m.mode === mode)?.meaning}>
        <Choice
          label="When the game needs the whole graphics card"
          value={mode}
          onChange={setMode}
          options={ENCODER_MODES.map((m) => ({ value: m.mode, name: m.name, note: m.meaning }))}
        />
      </Row>
      <ScreenRow screens={screens} screen={screen} />
      <Row
        id="pointer"
        note={
          pointer && video.capture_mode === "dxgi_monitor"
            ? "On a screen that Windows shows turned by 90 degrees it stays out of the picture"
            : undefined
        }
      >
        <Switch label="Show the mouse pointer" on={pointer} onChange={setPointer} />
      </Row>
      <Row id="desktop" note={desktop ? "While no game runs, the whole screen is recorded" : undefined}>
        <Switch label="Record the desktop too" on={desktop} onChange={setDesktop} />
      </Row>
      <Row
        id="always-games"
        note={always.length > 0 && !isListOpen ? namesOf(always) : undefined}
        below={
          isListOpen && (
            <ProgramList
              label="Programs that always count as games"
              entries={always}
              keepsPath
              empty="None. LumaClip notices nearly every game by itself."
              change={(edit) => change((d) => (d.video.forced_game_executables = edit(d.video.forced_game_executables ?? [])))}
              onAdded={(entry) => {
                // The other list wins in the recorder: on both, a program is not recorded.
                const clash = (e: string) => exeEntriesOverlap(e, entry);
                const wasNever = (video.ignored_game_executables ?? []).some(clash);
                change(
                  (d) =>
                    (d.video.ignored_game_executables = (d.video.ignored_game_executables ?? []).filter((e) => !clash(e)))
                );
                return wasNever ? 'It is off the list "Never record these games" now.' : null;
              }}
            />
          )
        }
      >
        <ListButton label="Programs that always count as games" count={always.length} open={isListOpen} onToggle={setListOpen} />
      </Row>
      <Row
        id="autostart"
        note={
          autostart?.blocked_by_windows
            ? "Switched off in Task Manager. Only you can switch it on again, there: Startup apps, LumaClip, Enable"
            : draft.start_with_windows
              ? "Quietly, in the tray"
              : "Off: LumaClip only records after you have started it"
        }
      >
        <Switch
          label="Start with Windows"
          on={draft.start_with_windows && !autostart?.blocked_by_windows}
          disabled={autostart?.blocked_by_windows}
          onChange={(on) => change((d) => (d.start_with_windows = on))}
        />
      </Row>
    </Part>
  );
}

/** Folds a list out below its row. */
export function ListButton({
  label,
  count,
  open,
  onToggle,
}: {
  label: string;
  count: number;
  open: boolean;
  onToggle: (open: boolean) => void;
}) {
  const text = open ? "Close the list" : count === 0 ? "Add one" : "Change the list";
  return (
    <button type="button" className="set-value" aria-expanded={open} aria-label={`${label}: ${text}`} onClick={() => onToggle(!open)}>
      {text}
    </button>
  );
}

function OwnQuality({ height }: { height: number }) {
  const { draft, change } = useForm();
  const { video } = draft;
  const real = recordingBitrateLimitMbps(video, height);
  return (
    <div className="set-lines">
      <div className="row">
        <span className="grow">
          At most
          {real > video.custom_max_bitrate_mbps && (
            <small className="dim"> (HEVC gets 30 % more than this: {real} Mbps)</small>
          )}
        </span>
        <NumberBox
          label="At most"
          value={video.custom_max_bitrate_mbps}
          min={MIN_CUSTOM_BITRATE_MBPS}
          max={MAX_CUSTOM_BITRATE_MBPS}
          unit="Mbps"
          onChange={(n) => change((d) => (d.video.custom_max_bitrate_mbps = n))}
        />
      </div>
      <div className="row">
        <span className="grow">
          Sharpness it aims for
          <small className="dim"> (a lower number is sharper: 26 is Balanced, 20 is High, 18 is Highest)</small>
        </span>
        <NumberBox
          label="Sharpness it aims for"
          value={video.custom_cq}
          min={MIN_CUSTOM_CQ}
          max={MAX_CUSTOM_CQ}
          unit="CQ"
          onChange={(n) => change((d) => (d.video.custom_cq = n))}
        />
      </div>
    </div>
  );
}

/** One that is unplugged stays on the list: it comes back, and then it is still the chosen one. */
function ScreenRow({ screens, screen }: { screens: MonitorInfo[] | null; screen: MonitorInfo | null }) {
  const { draft, change } = useForm();
  const { card } = useHardware();
  const { monitor_id: id, capture_mode, allow_desktop_recording } = draft.video;
  const missing = id && screens && !screens.some((s) => s.id === id) ? id : null;
  const options: Option<string>[] = (screens ?? []).map((s) => ({
    value: s.id,
    name: s.name,
    note: `${s.width} x ${s.height}, ${s.hz} Hz${s.hdr ? ", HDR" : ""}${s.primary ? ", the main one" : ""}`,
  }));
  if (missing) {
    options.push({
      value: missing,
      name: `${nameBefore(missing) ?? "The screen you chose"} (not connected)`,
      disabled: true,
    });
  }
  const matters = capture_mode === "dxgi_monitor" || allow_desktop_recording;
  const several = options.length > 1 || (screens === null && (card?.monitors.length ?? 0) > 1);
  return (
    <Row
      id="screen"
      when={matters && several}
      note={matters ? undefined : "Makes no difference now: a game is recorded on whatever screen it is"}
      warning={missing ? "This screen is not connected" : undefined}
    >
      <Choice
        label="Which screen"
        value={missing ?? screen?.id ?? ""}
        options={options}
        text={options.length === 0 ? "The main one" : undefined}
        disabled={options.length < 2}
        onChange={(chosen) =>
          change((d) => {
            d.video.monitor_id = chosen;
            d.video.monitor_index = screens?.find((s) => s.id === chosen)?.index ?? d.video.monitor_index;
          })
        }
      />
    </Row>
  );
}
