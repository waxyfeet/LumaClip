// The right column: where the clip goes, what comes out there, and the button for it.
import type { ReactNode } from "react";
import { openYoutubeStudio } from "../../api";
import { useJobButton } from "../../kit/controls";
import { useDiscordLimit } from "../../kit/DiscordLimit";
import { Icon, type IconName } from "../../kit/icons";
import { useKeys } from "../../kit/keys";
import { useStore } from "../../state/store";
import { toast, toastError } from "../../state/toasts";
import { useOpen } from "../open";
import { destination, goTo, type Destination } from "./destination";
import { Discord } from "./Discord";
import { AFile, fileRequest, keepHdr, Shorts, YouTube } from "./Files";
import { Looks } from "./Looks";
import { FinishedFile, MainButton, useFinished } from "./MainButton";
import { More } from "./More";
import { Post } from "./Post";
import { Replace, useUntouched } from "./Replace";

/** `inert`: the recording is being replaced, and what is set here belongs to the old one. */
export function Send({ inert }: { inert: boolean }) {
  const open = useOpen();
  const { clip, session, planner } = open;
  const to = useStore(destination);
  const hdrFile = useStore(keepHdr);
  const limit_mb = useDiscordLimit();
  const tooLong = useStore(planner.plans, (p) => p.now?.fits === false);
  // Held here, not in the part for Discord: Ctrl+C works from everywhere.
  const copy = useJobButton(() => {
    if (planner.plans.get().now?.fits !== false) {
      return { kind: "copy_for_discord", clip_ids: [clip.id], edit: session.now, limit_mb };
    }
    toast(`Too long for ${limit_mb} MB. Keep less of it first.`, { key: "too long" });
    return null;
  });
  useKeys((key, e) => {
    if (key !== "Ctrl+C") return false;
    // A piece of text that is marked is meant.
    if (window.getSelection()?.toString()) return false;
    if (e.repeat) return true;
    goTo("discord", open);
    void copy.run();
    return true;
  });
  const normalColours = clip.is_hdr && (to === "discord" || to === "shorts" || (to === "file" && !hdrFile));
  return (
    <aside className="ed-send" aria-label="Send it to" inert={inert}>
      <h2>Send it to</h2>
      <Destinations to={to} limitMb={limit_mb} />
      {to === "discord" ? (
        <Column
          foot={
            <>
              <MainButton job={copy} icon="copy" done="Copied. Press Ctrl+V in Discord" keys="Ctrl C" disabled={tooLong}>
                Copy for Discord
              </MainButton>
              <div className="ed-pair">
                <Post />
                <More withReplace />
              </div>
            </>
          }
        >
          <Discord />
          {normalColours && <Looks />}
        </Column>
      ) : (
        <SaveFile key={to} to={to}>
          {normalColours && <Looks />}
        </SaveFile>
      )}
    </aside>
  );
}

interface ColumnProps {
  children: ReactNode;
  foot: ReactNode;
  /** The last line: what becomes of the recording. */
  note?: string;
}

function Column({ children, foot, note = "The recording itself is never changed." }: ColumnProps) {
  return (
    <>
      <div className="ed-scroll">{children}</div>
      <div className="ed-foot">
        {foot}
        <p className="small soft">{note}</p>
      </div>
    </>
  );
}

function SaveFile({ to, children }: { to: "shorts" | "youtube" | "file"; children: ReactNode }) {
  const { clip, session } = useOpen();
  const job = useJobButton(() => fileRequest(clip, session.now, to));
  const file = useFinished(job);
  const untouched = useUntouched();
  return (
    <Column
      note={untouched ? "Nothing is changed yet, so nothing to replace." : "Saving a file leaves the recording as it is."}
      foot={
        <>
          {file && (
            <FinishedFile file={file}>
              {to === "youtube" && (
                <button type="button" className="btn" onClick={() => void openYoutubeStudio().catch((e) => toastError("Not opened", e))}>
                  <Icon name="external" />
                  Open YouTube Studio
                </button>
              )}
            </FinishedFile>
          )}
          <MainButton job={job} icon="file" done="Saved">
            Save the file
          </MainButton>
          <div className="ed-pair ed-replace">
            <Replace />
            <More />
          </div>
        </>
      }
    >
      {to === "shorts" ? <Shorts /> : to === "youtube" ? <YouTube /> : <AFile />}
      {children}
    </Column>
  );
}

function Destinations({ to, limitMb }: { to: Destination; limitMb: number }) {
  const open = useOpen();
  const hdr = open.clip.is_hdr;
  const places: { to: Destination; name: string; icon: IconName; note: string }[] = [
    { to: "discord", name: "Discord", icon: "copy", note: `${limitMb} MB` },
    { to: "shorts", name: "Shorts, TikTok, Reels", icon: "phone", note: "tall, 1080p" },
    { to: "youtube", name: "YouTube", icon: "play", note: hdr ? "stays HDR" : "as recorded" },
    { to: "file", name: "A file", icon: "file", note: "your choice" },
  ];
  return (
    <div className="ed-places" role="group" aria-label="Where to">
      {places.map((p) => (
        <button key={p.to} type="button" aria-pressed={p.to === to} onClick={() => goTo(p.to, open)}>
          <Icon name={p.icon} />
          <span className="cut">{p.name}</span>
          <small>{p.note}</small>
        </button>
      ))}
    </div>
  );
}
