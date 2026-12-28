// The first start, on one page: what LumaClip will do, in sentences that can be changed,
// and the proof that it does.
import { useCallback, useEffect, useRef, useState } from "react";
import { markOnboardingCompleted } from "../api";
import { Lamp } from "../kit/Lamp";
import { useKeys } from "../kit/keys";
import { nameBefore, useMicrophones, useScreens } from "../settings/devices";
import { whyForGood } from "../library/words";
import { FormProvider, useSettingsForm, type Form } from "../settings/form";
import { useOutlook } from "../settings/StoragePart";
import { readConfig, useHardware } from "../state/config";
import { agreesToLimit } from "../settings/Settings";
import { mayNotStartAgain } from "../settings/words";
import { startRecorderAgain, telemetry, useHealth } from "../state/recorder";
import { useStore } from "../state/store";
import { sentence, toastError } from "../state/toasts";
import { showStart } from "../state/view";
import type { RecorderHealth } from "../types";
import { chosenScreen } from "../utils/recording";
import { mergeSettings, waitsForNextGame } from "../utils/settings";
import { Choices } from "./Choices";
import { NoCard, NoFfmpeg, foundText, useFfmpeg } from "./Missing";
import { Proof, type Waiting } from "./Proof";
import { sentences, type PartId } from "./sentences";
import { useProof } from "./useProof";
import "../settings/settings.css";
import "./start.css";

const isStillOn = ({ game }: Waiting, health: RecorderHealth): boolean =>
  mayNotStartAgain(health) && health.game === game;

/**
 * Every change counts at once: what is tried below is what is set. Gives back why one did
 * not, and what has to wait for the next game; `settled` waits until nothing of this is
 * under way. `anew` lets the recorder begin again.
 */
export function useSavedAtOnce(form: Form | null, save: (form: Form) => Promise<void>, anew: () => Promise<void>) {
  const [refused, setRefused] = useState<string | null>(null);
  const [waiting, setWaiting] = useState<Waiting | null>(null);
  // The next game, also the same one started again, is recorded with what is set now.
  const isOver = useStore(telemetry, (t) => waiting !== null && !!t && !isStillOn(waiting, t.health));
  useEffect(() => {
    if (isOver) setWaiting(null);
  }, [isOver]);

  const newest = useRef(form);
  newest.current = form;
  // Saved is one after the other. What is changed during that comes in the next round.
  const isSaving = useRef(false);
  const [round, setRound] = useState(0);
  const tried = useRef("");
  /** The next round is of changes from before `refused` was said: it does not take it back. */
  const isFromBefore = useRef(false);
  const running = useRef<Promise<unknown>>(Promise.resolve());
  const wantSettled = useRef<(() => void)[]>([]);
  useEffect(() => {
    if (isSaving.current) return;
    const wanted = form && form.changed.length > 0 ? JSON.stringify(form.draft) : "";
    // The same once more: it is saved, and Windows or the program has set it otherwise.
    const isNew = wanted !== "" && wanted !== tried.current;
    tried.current = wanted;
    const staysRefused = isFromBefore.current;
    isFromBefore.current = false;
    if (!form || !isNew) {
      wantSettled.current.splice(0).forEach((go) => go());
      return;
    }
    const { saved, draft, change } = form;
    // Only what this round wanted: what was changed since then is still to be saved.
    const putBack = () => change((d, now) => Object.assign(d, mergeSettings(draft, d, now)));
    const saveIt = async (): Promise<boolean> => {
      try {
        const agrees = await agreesToLimit(form, () => newest.current?.draft ?? draft);
        if (agrees) {
          await save(form);
          if (!staysRefused) setRefused(null);
          return true;
        }
        // Null: another limit is wanted by now, or none. The next round is about that.
        if (agrees === null) tried.current = "";
        else {
          // Asked was only about these two: what else was changed is still to be saved.
          change((d, now) => {
            const { max_unstarred_storage_gb, clips_dir } = mergeSettings(draft, d, now).buffer;
            Object.assign(d.buffer, { max_unstarred_storage_gb, clips_dir });
          });
        }
      } catch (e) {
        isFromBefore.current = true;
        setRefused(sentence(e));
        // Somebody waits for the end of this to leave the page: it will not be read there.
        if (wantSettled.current.length > 0) toastError("A change could not be made", e);
        putBack();
      } finally {
        isSaving.current = false;
        setRound((n) => n + 1);
      }
      return false;
    };
    const saveAndTell = async () => {
      if (!(await saveIt()) || !waitsForNextGame(saved, draft)) return;
      const health = telemetry.get()?.health;
      if (!health || !mayNotStartAgain(health)) return anew();
      setWaiting((was) => (was && isStillOn(was, health) ? was : { game: health.game, before: saved }));
    };
    isSaving.current = true;
    running.current = Promise.all([running.current, saveAndTell()]).catch(console.error);
  }, [form, round, save, anew]);
  const settled = useCallback(async () => {
    await new Promise<void>((go) => {
      wantSettled.current.push(go);
      setRound((n) => n + 1);
    });
    await running.current;
  }, []);
  return { refused, waiting, settled };
}

export function FirstStart() {
  const { form, failed, save } = useSettingsForm();
  const { card, problem } = useHardware();
  const screens = useScreens();
  const microphones = useMicrophones();
  const [open, setOpen] = useState<PartId | null>(null);

  const cannotRecord = problem !== null || (card !== null && !card.supports_av1_10bit && !card.supports_hevc_10bit);
  const proof = useProof(form !== null && card !== null && !cannotRecord);
  const { ask } = proof;
  // By itself the recorder changes its picture and its length only with the next game.
  const anew = useRef(async () => {
    await startRecorderAgain();
    await ask();
  });
  const { refused, waiting, settled } = useSavedAtOnce(form, save, anew.current);
  const ffmpeg = useFfmpeg(form?.saved.ffmpeg_path ?? null);
  const room = form?.saved.buffer;
  const outlook = useOutlook(room?.max_unstarred_storage_gb ?? 0, room?.clips_dir ?? "");

  // Said and counted is the format that this card really records. What somebody has set
  // before stays: they have opened this page again.
  const codec = form?.saved.onboarding_completed ? undefined : form?.draft.video.codec;
  const change = form?.change;
  // Once: when it cannot be saved, it is back as it was.
  const isCodecSet = useRef(false);
  useEffect(() => {
    if (isCodecSet.current || !card || card.supports_av1_10bit || !card.supports_hevc_10bit || codec !== "av110_bit") return;
    isCodecSet.current = true;
    change?.((d) => (d.video.codec = "hevc10_bit"));
  }, [card, codec, change]);

  /** From here on the page takes no changes: they would come too late to be saved, or told. */
  const [isLeaving, setLeaving] = useState(false);
  const leave = async () => {
    setLeaving(true);
    await settled();
    await proof.clearUp().catch((e) => toastError("The clip of the test is still in your Library", e));
    try {
      await markOnboardingCompleted();
      void readConfig().catch(console.error);
    } catch (e) {
      toastError("LumaClip will show this page again at its next start", e);
    }
    showStart(false);
  };
  useKeys((key) => {
    if (key !== "Escape") return false;
    if (open) setOpen(null);
    else void leave();
    return true;
  });

  if (cannotRecord) return <NoCard reason={problem} onDone={() => void leave()} />;
  if (!form) {
    return (
      <main className="fs-nocard">
        {failed && (
          <>
            <h1>The settings could not be read</h1>
            <p>{failed}</p>
            <button type="button" className="btn main big" onClick={() => void readConfig().catch(console.error)}>
              Try again
            </button>
          </>
        )}
      </main>
    );
  }

  const { draft, autostart } = form;
  const screen = chosenScreen(draft.video, screens ?? []);
  const id = draft.audio.mic_device_id;
  const microphone = id
    ? (microphones?.find((m) => m.id === id)?.name ?? `${nameBefore(id) ?? "the one I chose"} (not connected)`)
    : null;
  const said = sentences(draft, {
    microphone,
    startsWithWindows: draft.start_with_windows && !autostart?.blocked_by_windows,
    forGood: outlook && whyForGood(outlook),
  });
  return (
    <FormProvider value={form}>
      <div className="fs" inert={isLeaving}>
        <header className="top">
          <Status />
          <p className="grow cut soft">{card && ffmpeg && foundText(card, screens, ffmpeg.found)}</p>
        </header>
        <main>
          <div>
            {ffmpeg && !ffmpeg.found && <NoFfmpeg />}
            <h1>This is what LumaClip will do</h1>
            <p className="soft">Change any underlined part, or leave it all as it is.</p>
            {said.map((pieces, i) => {
              const mine = pieces.find((p) => typeof p !== "string" && p.id === open);
              return (
                <section key={i}>
                  <p>
                    {pieces.map((piece, at) =>
                      typeof piece === "string" ? (
                        piece
                      ) : (
                        <Part
                          key={`${piece.id}${at}`}
                          text={piece.text}
                          isOpen={piece.id === open}
                          onPress={() => setOpen(piece.id === open ? null : piece.id)}
                        />
                      )
                    )}
                  </p>
                  {mine && open && (
                    <div className="fs-choices">
                      <Choices
                        part={open}
                        screenHeight={screen?.height ?? null}
                        microphones={microphones ?? []}
                        outlook={outlook}
                      />
                    </div>
                  )}
                </section>
              );
            })}
          </div>
        </main>
        <Proof proof={proof} refused={refused} waiting={waiting} onDone={() => void leave()} />
      </div>
    </FormProvider>
  );
}

/**
 * A part of a sentence that can be changed. Not a <button>: that would be a block of its own
 * as soon as it is too long for its line, and this breaks like the words around it.
 */
function Part({ text, isOpen, onPress }: { text: string; isOpen: boolean; onPress: () => void }) {
  return (
    <span
      role="button"
      tabIndex={0}
      aria-expanded={isOpen}
      onClick={onPress}
      onKeyDown={(e) => {
        if (e.key !== "Enter" && e.key !== " ") return;
        e.preventDefault();
        onPress();
      }}
    >
      {text}
    </span>
  );
}

/** The light and its words; it changes every second, the page does not. */
function Status() {
  const health = useHealth();
  return (
    <div className="fs-status">
      <Lamp health={health} />
      <b className="cut">{health.title}</b>
      <span className="cut soft">{health.line}</span>
    </div>
  );
}
