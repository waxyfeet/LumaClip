import { useEffect, useState } from "react";
import { getVersionInfo, openDownloadPage } from "../api";
import { toastError } from "../state/toasts";
import type { SettingsPart } from "../state/view";
import type { VersionInfo } from "../types";
import { PARTS } from "./rows";

interface NavProps {
  /** Null while one searches. */
  current: SettingsPart | null;
  onChoose: (part: SettingsPart) => void;
}

/** The parts at the left, and at the foot which LumaClip this is. */
export function Nav({ current, onChoose }: NavProps) {
  return (
    <div className="set-nav">
      <nav aria-label="Parts of the settings">
        {PARTS.map(({ id, name }) => (
          <button key={id} type="button" aria-current={id === current || undefined} onClick={() => onChoose(id)}>
            {name}
          </button>
        ))}
      </nav>
      <Version />
    </div>
  );
}

function Version() {
  const [info, setInfo] = useState<VersionInfo | null>(null);
  useEffect(() => {
    getVersionInfo().then(setInfo).catch(console.error);
  }, []);
  const built = info?.built && new Date(`${info.built}T12:00:00`);
  return (
    <p className="small dim">
      {info && (
        <span title={info.commit ? `Commit ${info.commit}` : undefined}>
          LumaClip {info.version}
          {built && <br />}
          {built && `from ${built.toLocaleDateString("en-GB", { day: "numeric", month: "long", year: "numeric" })}`}
        </span>
      )}
      <button
        type="button"
        className="link"
        onClick={() => void openDownloadPage().catch((e) => toastError("The page did not open", e))}
      >
        Open the download page
      </button>
    </p>
  );
}
