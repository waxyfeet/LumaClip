import { useState } from "react";
import { playSound } from "../api";
import { Switch } from "../kit/controls";
import { Icon } from "../kit/icons";
import { toastError } from "../state/toasts";
import { Choice, type Option } from "./controls";
import { nameBefore, useMicrophones, useProblem } from "./devices";
import { useField, useForm } from "./form";
import { ProgramList } from "./ProgramList";
import { ListButton, namesOf } from "./RecordingPart";
import { Part, Row } from "./Row";

/** How loud a moment has to be, as the recorder can really hear it. */
const LOUD: readonly Option<number>[] = [
  { value: -6, name: "Only very loud ones", note: "Explosions, shots close by" },
  { value: -12, name: "Loud ones", note: "Shots, shouts, a crowd" },
  { value: -18, name: "Less loud ones too", note: "Many marks, in quiet games most of all" },
];

/** What older versions offered in between counts as the nearest one. */
const loudnessOf = (db: number): number => (db >= -9 ? -6 : db >= -15 ? -12 : -18);

/** The second note comes after the first has died away, as with a real clip. */
const SAVED_AFTER_MS = 700;

export function SoundPart() {
  const { draft, change } = useForm();
  const [game, setGame] = useField((c) => c.audio.capture_game_track, (d, on: boolean) => (d.audio.capture_game_track = on));
  const [voice, setVoice] = useField((c) => c.audio.capture_voice_track, (d, on: boolean) => (d.audio.capture_voice_track = on));
  const [music, setMusic] = useField(
    (c) => c.audio.capture_other_desktop_track,
    (d, on: boolean) => (d.audio.capture_other_desktop_track = on)
  );
  const [marks, setMarks] = useField(
    (c) => c.audio.auto_highlight_audio_spikes,
    (d, on: boolean) => (d.audio.auto_highlight_audio_spikes = on)
  );
  const [notice, setNotice] = useField((c) => c.show_save_toast, (d, on: boolean) => (d.show_save_toast = on));
  const [isListOpen, setListOpen] = useState(false);
  const programs = draft.audio.voice_app_executables;
  const voiceProblem = useProblem((p) => p.fix === "sound_settings" && /voice_|discord/i.test(p.code));

  return (
    <Part id="sound">
      <Row id="game-sound" note={game ? undefined : "Off: clips have no sound of the game"}>
        <Switch label="Record the game" on={game} onChange={setGame} />
      </Row>
      <Row
        id="voice-chat"
        note={
          voice
            ? `${namesOf(programs) || "No program"}, on a track of its own`
            : music
              ? "Off, but your friends' voices are in the track with music and browser"
              : "Off: your friends are not in the clips"
        }
        warning={voice && programs.length === 0 ? "No program is on the list, so nobody is heard" : voiceProblem}
        below={
          isListOpen && (
            <ProgramList
              label="Programs for voice chat"
              entries={programs}
              empty="None: no voice chat is recorded."
              change={(edit) => change((d) => (d.audio.voice_app_executables = edit(d.audio.voice_app_executables)))}
            />
          )
        }
      >
        {(voice || isListOpen) && (
          <ListButton label="Programs for voice chat" count={programs.length} open={isListOpen} onToggle={setListOpen} />
        )}
        <Switch label="Record voice chat" on={voice} onChange={setVoice} />
      </Row>
      <MicrophoneRow />
      <Row id="music">
        <Switch label="Record music and browser" on={music} onChange={setMusic} />
      </Row>
      <Row id="loud-moments">
        {marks && (
          <Choice
            label="How loud"
            value={loudnessOf(draft.audio.spike_threshold_db)}
            onChange={(db) => change((d) => (d.audio.spike_threshold_db = db))}
            options={LOUD}
          />
        )}
        <Switch label="Mark loud moments by itself" on={marks} onChange={setMarks} />
      </Row>
      <SoundsRow />
      <Row id="notice" note={notice ? undefined : "Off: only the sounds and the light in the tray tell you"}>
        <Switch label="Show a notice when a clip is saved" on={notice} onChange={setNotice} />
      </Row>
    </Part>
  );
}

/** One that is unplugged stays chosen: Windows gives it the same id when it is back. */
function MicrophoneRow() {
  const { draft, change } = useForm();
  const microphones = useMicrophones();
  const { capture_mic_track: on, mic_device_id } = draft.audio;
  const id = mic_device_id || null;
  const usual = microphones?.find((m) => m.is_default)?.name;
  const missing = id && microphones && !microphones.some((m) => m.id === id) ? id : null;
  const options: Option<string | null>[] = [
    { value: null, name: "The one Windows uses", note: usual },
    ...(microphones ?? []).map((m, i, all) => {
      const before = all.slice(0, i).filter((o) => o.name === m.name).length;
      return { value: m.id, name: before > 0 ? `${m.name} (${before + 1})` : m.name };
    }),
  ];
  if (missing) {
    options.push({ value: missing, name: `${nameBefore(missing) ?? "The one you chose"} (not connected)`, disabled: true });
  }
  const problem = useProblem((p) => /mic/i.test(p.code));
  const isSilent = missing !== null || (microphones !== null && microphones.length === 0);
  return (
    <Row
      id="microphone"
      note={on ? undefined : "Off: your own voice is not in the clips"}
      warning={
        !on
          ? undefined
          : isSilent
            ? missing
              ? "This microphone is not connected, so your voice is missing"
              : "Windows knows no microphone, so your voice is missing"
            : problem
      }
    >
      {on && (
        <Choice
          label="Which microphone"
          value={id}
          options={options}
          onChange={(chosen) => change((d) => (d.audio.mic_device_id = chosen))}
        />
      )}
      <Switch
        label="Record my microphone"
        on={on}
        onChange={(yes) => change((d) => (d.audio.capture_mic_track = yes))}
      />
    </Row>
  );
}

function SoundsRow() {
  const { draft, change } = useForm();
  const { enabled, volume } = draft.sounds;
  const test = () => {
    const fail = (e: unknown) => toastError("No sound could be played", e);
    playSound("pressed", volume).catch(fail);
    window.setTimeout(() => void playSound("saved", volume).catch(fail), SAVED_AFTER_MS);
  };
  return (
    <Row id="sounds">
      {enabled && (
        <>
          <button type="button" className="set-value" onClick={test}>
            <Icon name="volume" size={16} />
            Test
          </button>
          <input
            type="range"
            className="set-range"
            min={5}
            max={100}
            step={5}
            value={volume}
            aria-label="Volume of the sounds"
            aria-valuetext={`${volume} %`}
            title={`${volume} %`}
            style={{ "--at": `${((volume - 5) / 95) * 100}%` } as React.CSSProperties}
            onChange={(e) => change((d) => (d.sounds.volume = Number(e.target.value)))}
          />
        </>
      )}
      <Switch label="Sounds" on={enabled} onChange={(on) => change((d) => (d.sounds.enabled = on))} />
    </Row>
  );
}
