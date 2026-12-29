// Shared interactive sentence list for First Start onboarding and Settings Simple mode.
import type { ReactNode } from "react";
import { Icon, type IconName } from "../kit/icons";
import { useForm } from "../settings/form";
import { NORMAL, isSame } from "../settings/normal";
import type { AppConfig, AudioDeviceInfo, StorageOutlook } from "../types";
import { Choices } from "./Choices";
import type { PartId, Piece } from "./sentences";

export type StoryRowId = "replay" | "sound" | "storage" | "privacy" | "app";

export interface StoryRowMeta {
  id: StoryRowId;
  icon: IconName;
  label: string;
  parts: readonly PartId[];
}

/** Option A story-row grouping matching the five sentences produced by `sentences()`. */
export const STORY_ROWS: readonly StoryRowMeta[] = [
  { id: "replay", icon: "replay", label: "Replay", parts: ["length", "place", "size", "fps", "quality"] },
  { id: "sound", icon: "volume", label: "Sound", parts: ["sound", "microphone"] },
  { id: "storage", icon: "folder", label: "Storage", parts: ["folder", "limit"] },
  { id: "privacy", icon: "shield", label: "Privacy", parts: ["desktop", "private"] },
  { id: "app", icon: "monitor", label: "App", parts: ["autostart", "tell"] },
];

const PART_NORMAL_FIELDS: Partial<Record<PartId, readonly string[]>> = {
  length: ["buffer.replay_duration_secs"],
  place: ["buffer.storage_mode", "buffer.ring_dir"],
  size: ["video.resolution"],
  fps: ["video.fps"],
  quality: ["video.quality_tier", "video.custom_cq", "video.custom_max_bitrate_mbps"],
  sound: [
    "audio.capture_game_track",
    "audio.capture_voice_track",
    "audio.capture_mic_track",
    "audio.capture_other_desktop_track",
  ],
  microphone: ["audio.mic_device_id"],
  limit: ["buffer.max_unstarred_storage_gb"],
  desktop: ["video.allow_desktop_recording"],
  private: ["privacy.enabled", "privacy.blocked_executables", "privacy.blocked_title_substrings"],
  tell: ["sounds.enabled", "show_save_toast"],
};

const NORMAL_CONFIG = NORMAL as unknown as AppConfig;

/** Whether a sentence part differs from `NORMAL` defaults (ignoring unused custom quality numbers). */
export function isPartModifiedFromNormal(partId: PartId, config: AppConfig): boolean {
  const fields = PART_NORMAL_FIELDS[partId];
  if (!fields) return false;
  const activeFields =
    partId === "quality" && config.video.quality_tier !== "custom"
      ? fields.filter((path) => path === "video.quality_tier")
      : fields;
  return activeFields.some((path) => !isSame(path, config, NORMAL_CONFIG));
}

/** Whether any editable part in a Simple-mode story row differs from `NORMAL` defaults. */
export function isStoryRowModified(rowId: StoryRowId, config: AppConfig): boolean {
  const row = STORY_ROWS.find((item) => item.id === rowId);
  return row ? row.parts.some((partId) => isPartModifiedFromNormal(partId, config)) : false;
}

/** IDs of all Simple-mode story rows whose settings differ from `NORMAL` defaults. */
export const modifiedStoryRows = (config: AppConfig): StoryRowId[] =>
  STORY_ROWS.filter((row) => isStoryRowModified(row.id, config)).map((row) => row.id);

export interface SentenceListProps {
  said: Piece[][];
  open: PartId | null;
  onOpenChange: (next: PartId | null) => void;
  screenHeight: number | null;
  microphones: readonly AudioDeviceInfo[];
  outlook: StorageOutlook | null;
  /** `"onboarding"` keeps FirstStart's full-screen prose; `"settings"` renders Option A Story Rows + Inline Chips. */
  variant?: "onboarding" | "settings";
  /** Optional telemetry/advisory block rendered below the `Replay` sentence in `"settings"` variant. */
  replayMeta?: ReactNode;
}

export function SentenceList({
  said,
  open,
  onOpenChange,
  screenHeight,
  microphones,
  outlook,
  variant = "onboarding",
  replayMeta,
}: SentenceListProps) {
  const { draft } = useForm();
  const toggle = (id: PartId) => onOpenChange(open === id ? null : id);

  if (variant === "settings") {
    return (
      <div className="set-simple-rows">
        {said.map((pieces, i) => {
          const meta = STORY_ROWS[i];
          const mine = pieces.find((p) => typeof p !== "string" && p.id === open);
          const rowModified = meta ? isStoryRowModified(meta.id, draft) : false;
          return (
            <div
              key={meta?.id ?? i}
              className="set-simple-row"
              data-story-row={meta?.id}
              data-modified={rowModified || undefined}
            >
              <div className="set-simple-rail">
                {meta && <Icon name={meta.icon} size={15} />}
                <span>{meta?.label}</span>
                {rowModified && <span className="mod-dot" title="Differs from default" aria-label="Differs from default" />}
              </div>
              <div>
                <p className="set-simple-sentence">
                  {pieces.map((piece, at) => {
                    if (typeof piece === "string") return piece;
                    const chipModified = isPartModifiedFromNormal(piece.id, draft);
                    return (
                      <button
                        key={`${piece.id}${at}`}
                        type="button"
                        className="set-chip"
                        data-part={piece.id}
                        aria-expanded={piece.id === open}
                        onClick={() => toggle(piece.id)}
                      >
                        {chipModified && <span className="mod-dot" aria-label="Changed" />}
                        {piece.text}
                      </button>
                    );
                  })}
                </p>
                {meta?.id === "replay" && replayMeta}
                {mine && open && (
                  <div className="set-simple-drawer">
                    <Choices
                      part={open}
                      screenHeight={screenHeight}
                      microphones={microphones}
                      outlook={outlook}
                    />
                  </div>
                )}
              </div>
            </div>
          );
        })}
      </div>
    );
  }

  return (
    <>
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
                    onPress={() => toggle(piece.id)}
                  />
                )
              )}
            </p>
            {mine && open && (
              <div className="fs-choices">
                <Choices
                  part={open}
                  screenHeight={screenHeight}
                  microphones={microphones}
                  outlook={outlook}
                />
              </div>
            )}
          </section>
        );
      })}
    </>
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
