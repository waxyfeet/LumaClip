// Modal dialog for ordering clips, inspecting compatibility, and starting a stitch_clips job.
import { useEffect, useMemo, useState } from "react";
import { Dialog } from "../kit/Dialog";
import { Icon } from "../kit/icons";
import { useHardware } from "../state/config";
import { stitchClips, stitchPreflight } from "../state/jobs";
import { useLibrary } from "../state/library";
import type { ClipRecord } from "../types";
import { ownName, playedAt } from "../utils/clips";
import { timeOfDay } from "../utils/evenings";
import { clock, count } from "../utils/format";
import { Picture } from "./Picture";
import { pickNone } from "./place";
import {
  assessStitch,
  codecLabel,
  createStitchDefaults,
  formatClipSummary,
  formatResolution,
  reorderItems,
  suggestStitchTitle,
} from "./stitch";
import { sizeText } from "./words";

/** While the program has not said which clips need converting. */
const NONE: ReadonlySet<string> = new Set();

interface StitchDialogProps {
  clipIds: readonly string[];
  clips: readonly ClipRecord[];
  onClose: () => void;
}

export function StitchDialog({ clipIds, clips, onClose }: StitchDialogProps) {
  const offlineMap = useLibrary((l) => l.offline.clips);
  const { card } = useHardware();
  const initial = useMemo(() => {
    const idSet = new Set(clipIds);
    const chosen = clips.filter((c) => idSet.has(c.id));
    return createStitchDefaults(chosen);
    // Snapshot initial selection once per dialog open so reordering/options are stable.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);

  const [order, setOrder] = useState<string[]>(initial.clipIds);
  const [title, setTitle] = useState(initial.title);
  // Safety invariants: both opt-ins always default false on every dialog open.
  const [allowConvert, setAllowConvert] = useState(false);
  const [deleteOriginals, setDeleteOriginals] = useState(false);
  const [dragIndex, setDragIndex] = useState<number | null>(null);
  const [dragOverIndex, setDragOverIndex] = useState<number | null>(null);
  const [submitting, setSubmitting] = useState(false);
  // Which clips can only be joined by converting is in their files: asked once as the dialog
  // opens. Null until the answer is there, and nothing is started before it.
  const [needsConvertIds, setNeedsConvertIds] = useState<ReadonlySet<string> | null>(null);
  useEffect(() => {
    let open = true;
    void stitchPreflight(initial.clipIds).then((ids) => {
      if (open) setNeedsConvertIds(new Set(ids));
    });
    return () => {
      open = false;
    };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);

  const byId = useMemo(() => new Map(clips.map((c) => [c.id, c])), [clips]);
  const items = useMemo(
    () => order.map((id) => byId.get(id)).filter((c): c is ClipRecord => c !== undefined),
    [order, byId]
  );
  const offlineIds = useMemo(() => new Set(Object.keys(offlineMap)), [offlineMap]);
  // The format that a conversion gives is the one the job will write: HEVC on a card without
  // AV1, and where the card is not known, as the job decides it then.
  const supportsAv1Hw = card?.supports_av1_10bit ?? false;
  const assessment = useMemo(
    () =>
      assessStitch(items, { offlineIds, allowConvert, supportsAv1Hw, needsConvertIds: needsConvertIds ?? NONE }),
    [items, offlineIds, allowConvert, supportsAv1Hw, needsConvertIds]
  );
  const placeholder = useMemo(() => suggestStitchTitle(items), [items]);
  const outlierSet = useMemo(() => new Set(assessment.outlierIds), [assessment.outlierIds]);
  const convertOnlySet = useMemo(() => new Set(assessment.convertOnlyIds), [assessment.convertOnlyIds]);
  const audioPadSet = useMemo(() => new Set(assessment.audioPadIds), [assessment.audioPadIds]);
  const trimmedSet = useMemo(() => new Set(assessment.trimmedIds), [assessment.trimmedIds]);

  const willConvert =
    assessment.tier === 3 && allowConvert && assessment.offlineIds.length === 0 && items.length >= 2;
  const canRemove = items.length > 2;

  const moveClip = (from: number, to: number) => {
    setOrder((current) => reorderItems(current, from, to));
  };

  const removeClip = (id: string) => {
    if (!canRemove) return;
    setOrder((current) => (current.length <= 2 ? current : current.filter((itemId) => itemId !== id)));
  };

  const canStart = assessment.canSubmit && needsConvertIds !== null;

  const submit = async () => {
    if (!canStart || submitting) return;
    setSubmitting(true);
    const job = await stitchClips({
      clipIds: items.map((c) => c.id),
      title: title.trim() || null,
      allowConvert: assessment.tier === 3 && allowConvert,
      deleteOriginals,
    });
    setSubmitting(false);
    if (!job) return;
    pickNone();
    onClose();
  };

  const videoMismatchCount = assessment.outlierIds.filter((id) => !offlineIds.has(id)).length;
  const convertOnlyCount = assessment.convertOnlyIds.length;
  const lcd = assessment.lcd;
  /** Why these clips cannot be joined as they are: what the red line of a Tier 3 says. */
  const whyNotLossless = (anchor: ClipRecord) =>
    [
      videoMismatchCount > 0 &&
        `${count(videoMismatchCount, "outlier")} ${videoMismatchCount === 1 ? "doesn't" : "don't"} match ${formatResolution(anchor.width, anchor.height)} ${anchor.is_hdr ? "HDR" : "SDR"}, ${codecLabel(anchor.codec)}`,
      convertOnlyCount > 0 &&
        `${count(convertOnlyCount, "clip")} ${convertOnlyCount === 1 ? "was" : "were"} trimmed without re-encoding`,
    ]
      .filter(Boolean)
      .join(", and ");

  const canClose = () => {
    if (!submitting) onClose();
  };

  return (
    <Dialog title="Stitch clips together" className="lib-stitch" onClose={canClose}>
      <div className="stitch-body">
        {initial.excludedScreenshots > 0 && (
          <div className="stitch-note info">
            <span>
              {count(initial.excludedScreenshots, "screenshot")} skipped — only video clips can be stitched.
            </span>
          </div>
        )}

        {items.length < 2 ? (
          <div className="stitch-summary bad" role="alert">
            <span className="bad">Select at least 2 clips to stitch together.</span>
          </div>
        ) : assessment.offlineIds.length > 0 ? (
          <div className="stitch-summary bad" role="alert">
            <div className="stitch-summary-text">
              <span className="bad stitch-inline">
                <Icon name="warning" size={16} />
                {count(assessment.offlineIds.length, "clip")} not connected right now.
              </span>
              <span className="small soft">Remove the offline clip(s) below to continue.</span>
            </div>
          </div>
        ) : assessment.tier === 1 && assessment.anchor ? (
          <div className="stitch-summary ok">
            <span className="num">
              <strong>{clock(assessment.totalDurationMs)}</strong> · {sizeText(assessment.totalBytes)} ·{" "}
              {formatResolution(assessment.anchor.width, assessment.anchor.height)} {assessment.anchor.fps}{" "}
              {assessment.anchor.is_hdr ? "HDR" : "SDR"} · {codecLabel(assessment.anchor.codec)} ·{" "}
              {count(assessment.anchorTrackCount, "track")}
            </span>
            <span className="small stitch-live">Lossless — nothing re-encoded</span>
          </div>
        ) : assessment.tier === 2 && assessment.anchor && lcd ? (
          <>
            <div className="stitch-summary ok">
              <span className="num">
                <strong>{clock(assessment.totalDurationMs)}</strong> · {sizeText(assessment.totalBytes)} ·{" "}
                {formatResolution(assessment.anchor.width, assessment.anchor.height)} {assessment.anchor.fps}{" "}
                {assessment.anchor.is_hdr ? "HDR" : "SDR"} · {count(lcd.trackCount, "track")}
              </span>
              <span className="small stitch-live">Lossless video · silent audio pad</span>
            </div>
            <div className="stitch-note info">
              <span>
                All video matches — video stays 100% lossless. Missing audio lanes are padded with silence so separate
                voice/mic controls keep working.
              </span>
            </div>
          </>
        ) : assessment.tier === 3 && assessment.anchor && lcd ? (
          <div className={willConvert ? "stitch-summary amber" : "stitch-summary bad"}>
            <div className="stitch-summary-text">
              {willConvert ? (
                <>
                  <span className="stitch-amber stitch-summary-head">
                    Convert target: {formatResolution(lcd.width, lcd.height)} · {lcd.fps} fps ·{" "}
                    {lcd.isHdr ? "HDR" : "SDR"} · {codecLabel(lcd.codec)} · {count(lcd.trackCount, "track")}
                  </span>
                  <span className="small soft">
                    Single-pass GPU encode to match all {items.length} clips
                    {!lcd.isHdr && items.some((c) => c.is_hdr) ? " · HDR converted to SDR" : ""}.
                  </span>
                </>
              ) : (
                <>
                  <span className="bad stitch-inline">
                    <Icon name="warning" size={16} />
                    Cannot stitch losslessly: {whyNotLossless(assessment.anchor)}.
                  </span>
                  <span className="small soft">
                    Remove the flagged clip(s) for instant lossless stitching, or convert all {items.length} clips to
                    match.
                  </span>
                </>
              )}
            </div>
            <label className="stitch-check-pill">
              <input
                type="checkbox"
                checked={allowConvert}
                onChange={(e) => setAllowConvert(e.target.checked)}
              />
              <span>Convert to match</span>
            </label>
          </div>
        ) : null}

        <p className="small dim">Ordered oldest first so replays play forward. Drag rows or use ↑ / ↓ to reorder.</p>

        <ol className="stitch-list" aria-label="Clips in stitch order">
          {items.map((clip, idx) => {
            const isOutlier = outlierSet.has(clip.id);
            const isOffline = offlineIds.has(clip.id);
            const isAudioPad = audioPadSet.has(clip.id);
            const isTrimmed = trimmedSet.has(clip.id);
            const name = ownName(clip) ?? clip.game_name;
            const time = timeOfDay(playedAt(clip));
            const reason = assessment.mismatchReasons[clip.id];
            // In the format of the others, but its file keeps footage that it does not show.
            const isConvertOnly = convertOnlySet.has(clip.id);
            const isFlagged = isOutlier || isConvertOnly;
            const differsFromTarget =
              lcd !== null &&
              (clip.width !== lcd.width ||
                clip.height !== lcd.height ||
                clip.fps !== lcd.fps ||
                clip.is_hdr !== lcd.isHdr ||
                clip.codec !== lcd.codec ||
                clip.tracks.length !== lcd.trackCount);
            const needsConvert = willConvert && (differsFromTarget || isConvertOnly);

            const rowClass = [
              "stitch-row",
              dragIndex === idx && "is-dragging",
              dragOverIndex === idx && dragIndex !== idx && "is-drag-over",
              isFlagged && !willConvert && "is-mismatch",
              needsConvert && "is-convert",
            ]
              .filter(Boolean)
              .join(" ");

            return (
              <li
                key={clip.id}
                className={rowClass}
                draggable={items.length > 1 && !submitting}
                onDragStart={(e) => {
                  setDragIndex(idx);
                  e.dataTransfer.effectAllowed = "move";
                  e.dataTransfer.setData("text/plain", String(idx));
                }}
                onDragEnd={() => {
                  setDragIndex(null);
                  setDragOverIndex(null);
                }}
                onDragOver={(e) => {
                  e.preventDefault();
                  if (dragIndex !== null && dragIndex !== idx) setDragOverIndex(idx);
                }}
                onDragLeave={() => {
                  if (dragOverIndex === idx) setDragOverIndex(null);
                }}
                onDrop={(e) => {
                  e.preventDefault();
                  if (dragIndex !== null && dragIndex !== idx) moveClip(dragIndex, idx);
                  setDragIndex(null);
                  setDragOverIndex(null);
                }}
              >
                <span className="stitch-grip" title="Drag to reorder" aria-hidden="true">
                  <Icon name="grip" size={14} />
                </span>
                <span className="stitch-idx num">{idx + 1}</span>
                <div className="stitch-thumb">
                  <Picture clip={clip} />
                  <span className="num">{clock(clip.duration_ms)}</span>
                </div>
                <div className="stitch-meta">
                  <div className="row stitch-title-row">
                    <strong className="cut">{name}</strong>
                    <span className="num small dim">{time}</span>
                    {clip.starred && (
                      <span className="stitch-star" title="Starred">
                        <Icon name="star" size={12} solid />
                      </span>
                    )}
                    {isTrimmed && <span className="stitch-tag amber">trimmed in editor</span>}
                  </div>
                  <div className="small dim cut">
                    {isFlagged && !willConvert ? (
                      <span className="bad">{isOffline || isConvertOnly ? reason : `Outlier: ${reason}`}</span>
                    ) : needsConvert && lcd && !differsFromTarget ? (
                      <span className="stitch-amber">Will convert: trimmed without re-encoding</span>
                    ) : needsConvert && lcd ? (
                      <span className="stitch-amber">
                        Will convert: {formatResolution(clip.width, clip.height)} {clip.is_hdr ? "HDR" : "SDR"}{" "}
                        {codecLabel(clip.codec)} → {formatResolution(lcd.width, lcd.height)}{" "}
                        {lcd.isHdr ? "HDR" : "SDR"} {codecLabel(lcd.codec)}
                      </span>
                    ) : (
                      <>
                        {formatClipSummary(clip)} · {sizeText(clip.file_size_bytes)}
                        {isAudioPad && <span className="stitch-live"> · pads silent audio</span>}
                      </>
                    )}
                  </div>
                </div>
                <div className="stitch-actions">
                  <button
                    type="button"
                    className="stitch-icon-btn"
                    disabled={idx === 0 || submitting}
                    aria-label={`Move ${name} up`}
                    title="Move up"
                    onClick={() => moveClip(idx, idx - 1)}
                  >
                    <Icon name="up" size={14} />
                  </button>
                  <button
                    type="button"
                    className="stitch-icon-btn"
                    disabled={idx === items.length - 1 || submitting}
                    aria-label={`Move ${name} down`}
                    title="Move down"
                    onClick={() => moveClip(idx, idx + 1)}
                  >
                    <Icon name="down" size={14} />
                  </button>
                  <button
                    type="button"
                    className="stitch-icon-btn"
                    disabled={!canRemove || submitting}
                    aria-label={`Remove ${name} from stitch`}
                    title={canRemove ? "Remove from stitch" : "At least 2 clips are needed to stitch"}
                    onClick={() => removeClip(clip.id)}
                  >
                    <Icon name="close" size={14} />
                  </button>
                </div>
              </li>
            );
          })}
        </ol>

        {assessment.overlaps.length > 0 && (
          <div className="stitch-note amber">
            <Icon name="warning" size={15} />
            <span>
              {assessment.overlaps[0].message}
              {assessment.overlaps.length > 1
                ? ` (+${assessment.overlaps.length - 1} more overlap)`
                : ""}
            </span>
          </div>
        )}

        {assessment.hasEditedSource && (
          <div className="stitch-note info">
            <span>
              Uses the full original recordings so nothing extra is re-encoded. If a previously trimmed clip cannot be
              concatenated losslessly, LumaClip will tell you to convert it.
            </span>
          </div>
        )}

        <label className="stitch-field">
          <span>Name (optional)</span>
          <input
            type="text"
            value={title}
            placeholder={placeholder}
            disabled={submitting}
            onChange={(e) => setTitle(e.target.value)}
          />
        </label>

        <label className={deleteOriginals ? "stitch-opt is-on" : "stitch-opt"}>
          <input
            type="checkbox"
            checked={deleteOriginals}
            disabled={submitting}
            onChange={(e) => setDeleteOriginals(e.target.checked)}
          />
          <div>
            <div className="stitch-opt-title">Delete original clips after</div>
            <div className={deleteOriginals ? "small stitch-amber" : "small dim"}>
              {deleteOriginals
                ? `Moves the ${count(items.length, "original clip")} to the Recycle Bin once the new clip is safely saved. On drives without a Recycle Bin, Windows deletes them for good.`
                : "Off by default. Moves them to the Recycle Bin once the new clip is safely saved."}
            </div>
            {deleteOriginals && assessment.starredCount > 0 && (
              <div className="small stitch-amber">
                Includes {count(assessment.starredCount, "starred clip")}.
              </div>
            )}
          </div>
        </label>
      </div>

      <footer className="stitch-foot">
        <span className={deleteOriginals ? "small stitch-amber grow" : "small dim grow"}>
          {deleteOriginals
            ? `Removes ${count(items.length, "original")} only after the new clip is saved.`
            : "Original clips are never changed or deleted."}
        </span>
        <button type="button" className="btn" disabled={submitting} onClick={onClose}>
          Cancel
        </button>
        <button
          type="button"
          className="btn main"
          disabled={!canStart || submitting}
          onClick={() => void submit()}
        >
          <Icon name="stitch" />
          {willConvert ? "Convert & stitch" : "Stitch together"}
        </button>
      </footer>
    </Dialog>
  );
}
