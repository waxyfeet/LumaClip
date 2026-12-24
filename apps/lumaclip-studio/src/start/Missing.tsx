// What LumaClip needs, whether this computer has it, and what to do when it does not.
import { useEffect, useState } from "react";
import { checkFfmpeg, pickFfmpeg } from "../api";
import { Icon } from "../kit/icons";
import { useForm } from "../settings/form";
import { sentence } from "../state/toasts";
import type { FfmpegStatus, HardwareCapabilities, MonitorInfo } from "../types";

/** "GeForce RTX 4070 found, HDR screen found" */
export function foundText(card: HardwareCapabilities, screens: readonly MonitorInfo[] | null, hasFfmpeg: boolean): string {
  const found = [card.gpu_name.replace(/^NVIDIA /i, ""), screens?.some((s) => s.hdr) && "HDR screen"]
    .filter(Boolean)
    .map((what) => `${what} found`)
    .join(", ");
  return hasFfmpeg ? `${found}. Everything LumaClip needs is here.` : `${found}. FFmpeg is missing.`;
}

/** Looks again when the window comes back: FFmpeg may have been installed meanwhile. */
export function useFfmpeg(path: string | null): FfmpegStatus | null {
  const [status, setStatus] = useState<FfmpegStatus | null>(null);
  useEffect(() => {
    let isGone = false;
    const look = () =>
      void checkFfmpeg(path ?? "")
        .then((now) => !isGone && setStatus(now))
        .catch(console.error);
    look();
    window.addEventListener("focus", look);
    return () => {
      isGone = true;
      window.removeEventListener("focus", look);
    };
  }, [path]);
  return status;
}

export function NoCard({ reason, onDone }: { reason: string | null; onDone: () => void }) {
  return (
    <main className="fs-nocard">
      <h1>LumaClip cannot record on this computer</h1>
      <p>
        It needs a GeForce RTX graphics card: every one from RTX 20 on can do it. The Library still works: you can watch,
        cut and send clips that were made elsewhere.
      </p>
      {reason && <p className="small dim">{reason}</p>}
      <button type="button" className="btn main big" onClick={onDone}>
        Open the Library
      </button>
    </main>
  );
}

export function NoFfmpeg() {
  const { change } = useForm();
  const [why, setWhy] = useState<string | null>(null);
  const choose = async () => {
    try {
      const path = await pickFfmpeg();
      if (path) change((d) => (d.ffmpeg_path = path));
    } catch (e) {
      setWhy(sentence(e));
    }
  };
  return (
    <div className="fs-missing">
      <h2>
        <Icon name="warning" size={22} />
        FFmpeg is missing
      </h2>
      <p>
        LumaClip still records and saves clips. But it cannot make copies for Discord, small pictures of your clips, or
        their sound tracks in the editor. The LumaClip installer brings FFmpeg along: run it once more.
      </p>
      <button type="button" className="btn" onClick={() => void choose()}>
        <Icon name="folder" />
        Or choose an ffmpeg.exe
      </button>
      {why && <p className="small bad">{why}</p>}
    </div>
  );
}
