// The foot of the first start: the player's own key press is the test.
import { useEffect, useState } from "react";
import { prepareEditorSound } from "../api";
import { useLaneSound, useRestingFilm } from "../kit/film";
import { Icon } from "../kit/icons";
import { keyCap } from "../kit/keys";
import { useSaidAboutKeys } from "../settings/devices";
import { useForm } from "../settings/form";
import { KeyField } from "../settings/KeyField";
import { lastName, waitingText } from "../settings/words";
import { pictureOf, useLibrary } from "../state/library";
import { isRecording, telemetry, useHealth } from "../state/recorder";
import { useStore } from "../state/store";
import type { AppConfig, PreparedAudioLane } from "../types";
import { hotkeyAction, keyWarning } from "../utils/hotkeys";
import { provenText, voiceIn } from "./sentences";
import type { useProof } from "./useProof";

/** The recorder needs a moment to start; after this it is asked why it has not. */
const STARTED_MS = 10_000;
/** Whoever has not pressed the key by now has perhaps pressed it in vain. */
const LATE_MS = 25_000;

/** True once `is` has been so for a while. */
function useForAWhile(is: boolean, ms: number): boolean {
  const [long, setLong] = useState(false);
  useEffect(() => {
    if (!is) return setLong(false);
    const timer = window.setTimeout(() => setLong(true), ms);
    return () => window.clearTimeout(timer);
  }, [is, ms]);
  return is && long;
}

/** Something was set that waits for the next game, so that nothing of this one is lost. */
export interface Waiting {
  /** Null: a recording of the desktop. */
  game: string | null;
  /** What it is recorded with. */
  before: AppConfig;
}

interface ProofProps {
  proof: ReturnType<typeof useProof>;
  /** Why the last change was not taken. */
  refused: string | null;
  waiting: Waiting | null;
  onDone: () => void;
}

export function Proof({ proof, refused, waiting, onDone }: ProofProps) {
  const { draft, saved, change } = useForm();
  const { clip, isKept, keep } = proof;
  const [isChoosing, setChoosing] = useState(false);
  const [keyNote, setKeyNote] = useState<string | null>(null);
  const key = keyCap(draft.hotkeys.save_replay);
  const taken = keyWarning("save_replay", saved.hotkeys.save_replay, useSaidAboutKeys());

  const isOn = useStore(telemetry, (t) => t !== null && isRecording(t.health));
  const state = useStore(telemetry, (t) => t?.health.problems[0]?.text ?? (t ? `${t.health.title}: ${t.health.line}` : ""));
  const isStuck = useForAWhile(!isOn && !clip, STARTED_MS);
  const isLate = useForAWhile(isOn && !clip && !isChoosing, LATE_MS);

  const lanes = useLanes(clip?.id ?? null);
  const voice = clip && lanes && draft.audio.capture_mic_track ? voiceIn(lanes) : null;

  const trouble =
    refused !== null
      ? `This could not be changed: ${refused}`
      : proof.problem !== null
        ? `The test cannot record: ${proof.problem}`
        : (taken ?? null);
  const hint = !draft.replay_enabled
    ? "Instant Replay is switched off, so nothing is kept that the key could save."
    : proof.nothing !== null
      ? `${proof.nothing} Wait a few seconds, then press it again.`
      : isStuck
        ? `LumaClip does not record your screen yet. ${state}`
        : isLate
          ? `Nothing has come yet. Press ${key} once more, with Fn if your keyboard has it, or use another key.`
          : (keyNote ?? "Your own key press is the test: you see and hear the clip it made.");

  return (
    <footer className="fs-proof" data-worked={clip ? true : undefined}>
      {clip && <Film key={clip.id} id={clip.id} lanes={lanes} />}
      <div className="grow">
        <div role="status">
          <h2>{clip ? provenText(clip.ms, voice) : isChoosing ? "Another key" : `Now press ${key}`}</h2>
          {trouble && <p className="bad">{trouble}</p>}
          <p className="soft">
            {!clip
              ? isChoosing
                ? `It saves ${lastName(draft.buffer.replay_duration_secs)}, in every game.`
                : hint
              : (clip.notes[0] ??
                (voice === "silent"
                  ? "Your microphone was silent. Say something and press the key again, or choose another microphone above."
                  : isKept || !clip.isTest
                    ? "It stays in your Library."
                    : "It is thrown away when you go on, unless you keep it."))}
          </p>
        </div>
        {waiting && <Waits {...waiting} />}
      </div>
      {clip ? (
        <>
          {clip.isTest && (
            <button type="button" className="btn" aria-pressed={isKept} onClick={() => keep(!isKept)}>
              {isKept && <Icon name="ok" />}
              {isKept ? "Kept" : "Keep it"}
            </button>
          )}
          <button type="button" className="btn main big" onClick={onDone}>
            Start playing
          </button>
        </>
      ) : (
        <>
          {!draft.replay_enabled && (
            <button type="button" className="btn" onClick={() => change((d) => (d.replay_enabled = true))}>
              Switch it on
            </button>
          )}
          {isChoosing ? (
            <KeyField
              field="save_replay"
              name="Save the last minutes"
              nameOf={(field) => hotkeyAction(field).name}
              hotkeys={draft.hotkeys}
              startsAtOnce
              onDone={() => setChoosing(false)}
              onChange={(hotkeys, note) => {
                change((d) => (d.hotkeys = hotkeys));
                setKeyNote(note);
              }}
            />
          ) : (
            <button type="button" className="btn" onClick={() => setChoosing(true)}>
              Use another key
            </button>
          )}
          <button type="button" className="btn plain" onClick={onDone}>
            Skip the test
          </button>
        </>
      )}
    </footer>
  );
}

/** In the words of Settings. They count the seconds, so they are not read out each time. */
function Waits({ before }: Waiting) {
  const { saved } = useForm();
  const text = waitingText(before, saved, useHealth());
  return text && <p className="soft">{text}</p>;
}

/** The sound tracks of the clip; null until they are there, and when they cannot be made. */
function useLanes(id: string | null): PreparedAudioLane[] | null {
  const [made, setMade] = useState<{ id: string; lanes: PreparedAudioLane[] } | null>(null);
  useEffect(() => {
    if (!id) return;
    let isGone = false;
    prepareEditorSound(id)
      .then((lanes) => !isGone && setMade({ id, lanes }))
      .catch(console.error);
    return () => {
      isGone = true;
    };
  }, [id]);
  return made && made.id === id ? made.lanes : null;
}

function Film({ id, lanes }: { id: string; lanes: PreparedAudioLane[] | null }) {
  const [film, setFilm] = useState<HTMLVideoElement | null>(null);
  const [isPlaying, setPlaying] = useState(false);
  const mediaBase = useLibrary((s) => s.mediaBase);
  const poster = useLibrary((s) => {
    const clip = s.clips?.find((c) => c.id === id);
    return clip ? pictureOf(clip, s) : null;
  });
  useLaneSound(film, lanes);
  useRestingFilm(film);
  const playOrStop = () => {
    if (!film) return;
    if (film.paused) film.play().catch(console.error);
    else film.pause();
  };
  return (
    <button
      type="button"
      className="fs-film"
      aria-label={isPlaying ? "Stop the clip" : "Play the clip"}
      title={isPlaying ? "Stop the clip" : "Play the clip"}
      onClick={playOrStop}
    >
      <video
        ref={setFilm}
        src={`${mediaBase}/video/${id}`}
        poster={poster ?? undefined}
        preload="metadata"
        playsInline
        onPlay={() => setPlaying(true)}
        onPause={() => setPlaying(false)}
      />
      {!isPlaying && (
        <span>
          <Icon name="play" size={26} solid />
        </span>
      )}
    </button>
  );
}
