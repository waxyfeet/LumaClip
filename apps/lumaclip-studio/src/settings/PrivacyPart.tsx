import { useState } from "react";
import { Switch } from "../kit/controls";
import { count } from "../utils/format";
import { exeEntriesOverlap } from "../utils/settings";
import { useForm } from "./form";
import { ProgramList, WordList } from "./ProgramList";
import { ListButton, namesOf } from "./RecordingPart";
import { Part, Row } from "./Row";

export function PrivacyPart() {
  const { draft, change } = useForm();
  const { privacy, video } = draft;
  const never = video.ignored_game_executables ?? [];
  const [open, setOpen] = useState<"private" | "never" | null>(null);
  const entries = privacy.blocked_executables.length + privacy.blocked_title_substrings.length;
  const listedNow = [
    privacy.blocked_executables.length > 0 && namesOf(privacy.blocked_executables),
    privacy.blocked_title_substrings.length > 0 &&
      `${count(privacy.blocked_title_substrings.length, "word")} in window titles`,
  ].filter(Boolean);

  return (
    <Part id="privacy">
      <Row
        id="private"
        note={
          privacy.enabled
            ? `While one is in front, only the game's own picture and sound are recorded. Where the whole screen is recorded, nothing is as long as it can be seen.${open === "private" || entries === 0 ? "" : ` On the list: ${listedNow.join("; ")}`}`
            : "Off: password managers and private browser windows are recorded like everything else"
        }
        warning={privacy.enabled && entries === 0 ? "The list is empty, so nothing is left out" : undefined}
        below={
          open === "private" && (
            <>
              <h4>Programs</h4>
              <ProgramList
                label="Programs that are private"
                entries={privacy.blocked_executables}
                empty="No programs: only the words below count."
                change={(edit) =>
                  change((d) => (d.privacy.blocked_executables = edit(d.privacy.blocked_executables)))
                }
              />
              <h4>Words in window titles</h4>
              <WordList
                label="Words in the titles of private windows"
                entries={privacy.blocked_title_substrings}
                change={(edit) =>
                  change((d) => (d.privacy.blocked_title_substrings = edit(d.privacy.blocked_title_substrings)))
                }
              />
            </>
          )
        }
      >
        {(privacy.enabled || open === "private") && (
          <ListButton
            label="Private programs and words"
            count={entries}
            open={open === "private"}
            onToggle={(on) => setOpen(on ? "private" : null)}
          />
        )}
        <Switch
          label="Keep private windows out of clips"
          on={privacy.enabled}
          onChange={(on) => change((d) => (d.privacy.enabled = on))}
        />
      </Row>
      <Row
        id="never"
        note={
          never.length > 0 && open !== "never"
            ? namesOf(never)
            : "For a program that LumaClip takes for a game, or a game you do not want in your clips"
        }
        below={
          open === "never" && (
            <ProgramList
              label="Games that are never recorded"
              entries={never}
              keepsPath
              empty="None."
              change={(edit) =>
                change((d) => (d.video.ignored_game_executables = edit(d.video.ignored_game_executables ?? [])))
              }
              onAdded={(entry) => {
                const clash = (e: string) => exeEntriesOverlap(e, entry);
                const wasAlways = (video.forced_game_executables ?? []).some(clash);
                change(
                  (d) =>
                    (d.video.forced_game_executables = (d.video.forced_game_executables ?? []).filter((e) => !clash(e)))
                );
                return wasAlways ? 'It is off the list "Programs that always count as games" now.' : null;
              }}
            />
          )
        }
      >
        <ListButton
          label="Games that are never recorded"
          count={never.length}
          open={open === "never"}
          onToggle={(on) => setOpen(on ? "never" : null)}
        />
      </Row>
    </Part>
  );
}
