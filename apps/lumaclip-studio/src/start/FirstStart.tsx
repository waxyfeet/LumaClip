// The first start, on one page: what LumaClip will do, in sentences that can be changed,
// and the proof that it does.
import { useEffect, useRef, useState } from "react";
import { markOnboardingCompleted } from "../api";
import { Lamp } from "../kit/Lamp";
import { useKeys } from "../kit/keys";
import { nameBefore, useMicrophones, useScreens } from "../settings/devices";
import { whyForGood } from "../library/words";
import { FormProvider, useSettingsForm, type Form } from "../settings/form";
import { useOutlook } from "../settings/StoragePart";
import { readConfig, useHardware } from "../state/config";
import { startRecorderAgain, useHealth } from "../state/recorder";
import { sentence, toastError } from "../state/toasts";
import { showStart } from "../state/view";
import { chosenScreen } from "../utils/recording";
import { waitsForNextGame } from "../utils/settings";
import { Choices } from "./Choices";
import { NoCard, NoFfmpeg, foundText, useFfmpeg } from "./Missing";
import { Proof } from "./Proof";
import { sentences, type PartId } from "./sentences";
import { useProof } from "./useProof";
import "../settings/settings.css";
import "./start.css";

/** Every change counts at once: what is tried below is what is set. Gives back why one did not. */
function useSavedAtOnce(form: Form | null, save: () => Promise<void>, afterwards: () => Promise<void>) {
  const [refused, setRefused] = useState<string | null>(null);
  const running = useRef<Promise<void>>(Promise.resolve());
  const tried = useRef("");
  useEffect(() => {
    if (!form || form.changed.length === 0) return;
    const { saved, draft, change } = form;
    const wanted = JSON.stringify(draft);
    if (tried.current === wanted) return;
    tried.current = wanted;
    const isForNextGame = waitsForNextGame(saved, draft);
    const saveIt = async () => {
      try {
        await save();
        setRefused(null);
        if (isForNextGame) await afterwards();
      } catch (e) {
        setRefused(sentence(e));
        change((d) => Object.assign(d, structuredClone(saved)));
      }
    };
    running.current = saveIt().finally(() => (tried.current = ""));
  }, [form, save, afterwards]);
  return { refused, running };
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
  // The recorder would only change its picture or its length with the next game.
  const anew = useRef(async () => {
    await startRecorderAgain();
    await ask();
  });
  const { refused, running } = useSavedAtOnce(form, save, anew.current);
  const ffmpeg = useFfmpeg(form?.saved.ffmpeg_path ?? null);
  const room = form?.saved.buffer;
  const outlook = useOutlook(room?.max_unstarred_storage_gb ?? 0, room?.clips_dir ?? "");

  // Said and counted is the format that this card really records. What somebody has set
  // before stays: they have opened this page again.
  const codec = form?.saved.onboarding_completed ? undefined : form?.draft.video.codec;
  const change = form?.change;
  useEffect(() => {
    if (!card || card.supports_av1_10bit || !card.supports_hevc_10bit || codec !== "av110_bit") return;
    change?.((d) => (d.video.codec = "hevc10_bit"));
  }, [card, codec, change]);

  const leave = async () => {
    await running.current;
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
      <div className="fs">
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
        <Proof proof={proof} refused={refused} onDone={() => void leave()} />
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
