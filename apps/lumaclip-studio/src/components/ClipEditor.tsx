import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import {
  ArrowLeft,
  Camera,
  Check,
  ChevronLeft,
  ChevronRight,
  ClipboardCopy,
  Crop,
  Download,
  ExternalLink,
  FolderOpen,
  Gauge,
  Keyboard,
  Minimize2,
  Pause,
  Pencil,
  Play,
  Redo2,
  Repeat,
  RotateCcw,
  Save,
  Scissors,
  Send,
  Settings,
  Sliders,
  Sparkles,
  Square,
  Trash2,
  Undo2,
  Upload,
  Volume2,
  X,
} from "lucide-react";
import { useCallback, useEffect, useId, useMemo, useRef, useState } from "react";
import {
  CUSTOM_SIZE_MAX_MB,
  CUSTOM_SIZE_MIN_MB,
  EXPORT_PRESETS,
  H264_MAX_DIMENSION,
  SIZE_CHOICES_MB,
  exportCropSize,
  exportPictureSize,
  limitAmong,
  cropApplies,
  formatFitDuration,
  presetInEffect,
  presetChoices,
  presetLimitExceeded,
  resolutionChoices,
  formatBytes,
  formatTimecode,
  parseCustomSizeMb,
  shrinkSaving,
  smallerChoices,
  type AppConfig,
  type AspectPreset,
  type ClipRecord,
  type CropSettings,
  type CutRangeMs,
  type DiscordFitPlan,
  type EditOptions,
  type ExportCodec,
  type ExportPreset,
  type ExportQuality,
  type ExportResult,
  type OutputOptions,
  type PreparedAudioLane,
  type PreparedEditorBundle,
  type SettingsTab,
  type ShrinkClipOutcome,
  type ShrinkStrength,
  type ToneMapAlgorithm,
  type ToneMapParams,
  type TrackMixSetting,
} from "../old-types";
import { HelpTip } from "./HelpTip";

const SHRINK_HELP =
  "Encodes the whole recording again at a lower bitrate and replaces the file, to free up disk space. Length, picture size, frame rate, HDR and every audio lane stay as they are; the picture loses some detail. Trims, snips and other edits open here are not applied. A clip that would not come out at least 10% smaller, or only far smaller than asked, is left as it is. Cannot be undone.";

// Shown beside "Normalize Audio Loudness" on every export tab.
const LOUDNESS_TIP =
  "Brings the overall volume of the exported video to a standard level (-16 LUFS). It does not change the balance between your audio lanes: use each lane's volume slider for that. Applies to exports only, not to Save as New Clip or Overwrite Original.";
const LOUDNESS_TIP_RECOMMENDATION = "ON for clips you post, so they are as loud as other videos.";

const LANE_COLORS = ["#38bdf8", "#a78bfa", "#34d399", "#94a3b8"];

const DEFAULT_TONEMAP: ToneMapParams = {
  algorithm: "bt2390",
  target_peak_nits: 203,
  exposure: 1.0,
  saturation: 1.05,
  contrast: 1.0,
};

const ASPECT_OPTIONS: Array<{ id: AspectPreset; label: string; ratio: number | null }> = [
  { id: "original", label: "Original", ratio: null },
  { id: "ratio16x9", label: "16:9", ratio: 16 / 9 },
  { id: "ratio9x16", label: "9:16", ratio: 9 / 16 },
  { id: "ratio1x1", label: "1:1", ratio: 1 },
];

function computeKeptSegmentsClient(
  startMs: number,
  endMs: number,
  cutRanges: CutRangeMs[]
): Array<[number, number]> {
  if (endMs <= startMs) return [];
  const clamped = cutRanges
    .map((c) => [Math.max(startMs, c.start_ms), Math.min(endMs, c.end_ms)] as [number, number])
    .filter(([s, e]) => e > s)
    .sort((a, b) => a[0] - b[0]);

  const merged: Array<[number, number]> = [];
  for (const [s, e] of clamped) {
    const last = merged[merged.length - 1];
    if (last && s <= last[1]) {
      last[1] = Math.max(last[1], e);
    } else {
      merged.push([s, e]);
    }
  }

  const kept: Array<[number, number]> = [];
  let cursor = startMs;
  for (const [cs, ce] of merged) {
    if (cs > cursor && cs - cursor >= 40) {
      kept.push([cursor, cs]);
    }
    cursor = Math.max(cursor, ce);
  }
  if (endMs > cursor && endMs - cursor >= 40) {
    kept.push([cursor, endMs]);
  }
  return kept;
}

function computeCropOverlayPct(
  srcW: number,
  srcH: number,
  crop: CropSettings | null
): { leftPct: number; topPct: number; widthPct: number; heightPct: number } | null {
  if (!crop || crop.aspect === "original" || srcW < 4 || srcH < 4) return null;
  const opt = ASPECT_OPTIONS.find((o) => o.id === crop.aspect);
  if (!opt || !opt.ratio) return null;
  const srcAr = srcW / srcH;
  const targetAr = opt.ratio;
  if (Math.abs(srcAr - targetAr) < 0.01) return null;

  let cropW = srcW;
  let cropH = srcH;
  if (srcAr > targetAr) {
    cropH = srcH;
    cropW = Math.min(srcW, Math.round(cropH * targetAr));
  } else {
    cropW = srcW;
    cropH = Math.min(srcH, Math.round(cropW / targetAr));
  }
  const widthPct = (cropW / srcW) * 100;
  const heightPct = (cropH / srcH) * 100;
  const leftPct = ((srcW - cropW) / srcW) * 100 * Math.max(0, Math.min(1, crop.pan_x));
  const topPct = ((srcH - cropH) / srcH) * 100 * Math.max(0, Math.min(1, crop.pan_y));
  return { leftPct, topPct, widthPct, heightPct };
}

interface ClipEditorProps {
  bundle: PreparedEditorBundle;
  config: AppConfig;
  onBack: () => void;
  onClipChanged: () => void;
  onClipUpdated: (clip: ClipRecord) => void;
  /** The Export tab's choices were written to the settings: keep the app's copy in step. */
  onExportChoicesRemembered: (choices: OutputOptions) => void;
  onOpenSettings: (tab?: SettingsTab) => void;
  onNotify: (msg: string) => void;
}

/** Status-line suffix explaining why a lossless (stream-copied) trim is longer than the selection. */
/**
 * Position (ms) of the middle of the previous/next frame. Stepping by a rounded
 * "milliseconds per frame" repeats a frame at 120/240 fps and skips one at 60 fps.
 */
function frameStepTargetMs(currentMs: number, fps: number, dir: 1 | -1): number {
  const f = Math.max(1, fps);
  const frame = Math.floor((currentMs * f) / 1000 + 1e-6) + dir;
  return ((Math.max(0, frame) + 0.5) * 1000) / f;
}


function keyframeLeadInNote(extraMs: number): string {
  if (!Number.isFinite(extraMs) || extraMs < 150) return "";
  return ` — starts ${(extraMs / 1000).toFixed(1)}s before your in-point, on the nearest keyframe (lossless trims can't cut between keyframes)`;
}

/** Largest attachment any Discord server accepts from a webhook (boost level 3). */
const WEBHOOK_MAX_MB = 100;

export function ClipEditor({
  bundle,
  config,
  onBack,
  onClipChanged,
  onClipUpdated,
  onExportChoicesRemembered,
  onOpenSettings,
  onNotify,
}: ClipEditorProps) {
  const [clip, setClip] = useState<ClipRecord>(bundle.clip);
  // The parent refreshes `bundle.clip` after a share/upload; pick up the new Shared Links
  // without replacing media fields the editor may have changed itself (Overwrite Original).
  useEffect(() => {
    setClip((prev) =>
      prev.id === bundle.clip.id && prev.uploads.length !== bundle.clip.uploads.length
        ? { ...prev, uploads: bundle.clip.uploads }
        : prev
    );
  }, [bundle.clip]);
  const [videoSrc, setVideoSrc] = useState<string>(bundle.video_url);
  const [audioTracks, setAudioTracks] = useState<PreparedAudioLane[]>(bundle.audio_tracks);
  const [audioReady, setAudioReady] = useState<boolean>(bundle.audio_ready);
  const [filmstripUrls, setFilmstripUrls] = useState<string[]>(bundle.filmstrip_urls);
  const [hydratingAudio, setHydratingAudio] = useState<boolean>(!bundle.audio_ready);
  const [generatingProxy, setGeneratingProxy] = useState<boolean>(false);
  const [reloadRev, setReloadRev] = useState<number>(0);

  const autoProxyAttemptedRef = useRef(false);
  const svgFilterId = useId().replace(/:/g, "_");
  const videoRef = useRef<HTMLVideoElement | null>(null);
  const canvasRef = useRef<HTMLCanvasElement | null>(null);
  const audioElsRef = useRef<HTMLAudioElement[]>([]);
  const gainNodesRef = useRef<GainNode[]>([]);
  const audioCtxRef = useRef<AudioContext | null>(null);
  const timelineRef = useRef<HTMLDivElement | null>(null);
  const videoWrapRef = useRef<HTMLDivElement | null>(null);
  const skimRafRef = useRef<number | null>(null);
  const lastSkimSeekAtRef = useRef<number>(0);

  const [title, setTitle] = useState(clip.title);
  const [editingTitle, setEditingTitle] = useState(false);
  const [titleDraft, setTitleDraft] = useState(clip.title);

  const [playing, setPlaying] = useState(false);
  const [loopSelection, setLoopSelection] = useState(true);
  const [videoBuffering, setVideoBuffering] = useState(false);
  const [videoError, setVideoError] = useState<string | null>(null);
  const [currentMs, setCurrentMs] = useState(0);
  const [skimMs, setSkimMs] = useState<number | null>(null);
  const [startMs, setStartMs] = useState(0);
  const [endMs, setEndMs] = useState(clip.duration_ms);
  const [splitScreen, setSplitScreen] = useState(false);
  const [curtainPct, setCurtainPct] = useState(50);
  const [confirmBackWhileBusy, setConfirmBackWhileBusy] = useState(false);
  const [confirmOverwrite, setConfirmOverwrite] = useState(false);
  const [confirmShrink, setConfirmShrink] = useState(false);

  useEffect(() => {
    if (!confirmOverwrite && !confirmShrink) return;
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.key === "Escape") {
        setConfirmOverwrite(false);
        setConfirmShrink(false);
      }
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, [confirmOverwrite, confirmShrink]);
  const [hoverNit, setHoverNit] = useState<{
    sec: number;
    peak: number;
    avg: number;
  } | null>(null);

  // Lightweight Editing Extras state
  const [bladeMarksMs, setBladeMarksMs] = useState<number[]>([]);
  const [cutRanges, setCutRanges] = useState<CutRangeMs[]>([]);
  const [selectedSegIdx, setSelectedSegIdx] = useState<number | null>(null);
  const [speed, setSpeed] = useState<0.5 | 1 | 2>(1);
  const [crop, setCrop] = useState<CropSettings | null>(null);
  const [audioFade, setAudioFade] = useState<boolean>(false);
  const [cutFade, setCutFade] = useState<boolean>(false);
  const [grabbingStill, setGrabbingStill] = useState<boolean>(false);

  // Undo / Redo history & Shortcuts popover
  type TimelineSnapshot = {
    startMs: number;
    endMs: number;
    bladeMarksMs: number[];
    cutRanges: CutRangeMs[];
  };
  const [undoStack, setUndoStack] = useState<TimelineSnapshot[]>([]);
  const [redoStack, setRedoStack] = useState<TimelineSnapshot[]>([]);
  const [showShortcuts, setShowShortcuts] = useState(false);
  const shortcutsRef = useRef<HTMLDivElement | null>(null);
  const handleDragSnapRef = useRef<{ snap: TimelineSnapshot; pushed: boolean } | null>(null);
  const slipDragRef = useRef<{
    originClientX: number;
    snap: TimelineSnapshot;
    pushed: boolean;
  } | null>(null);

  const timelineSnapshotRef = useRef<TimelineSnapshot>({
    startMs: 0,
    endMs: clip.duration_ms,
    bladeMarksMs: [],
    cutRanges: [],
  });
  timelineSnapshotRef.current = {
    startMs,
    endMs,
    bladeMarksMs,
    cutRanges,
  };

  useEffect(() => {
    if (!showShortcuts) return;
    const onPointerDown = (e: PointerEvent) => {
      if (shortcutsRef.current && !shortcutsRef.current.contains(e.target as Node)) {
        setShowShortcuts(false);
      }
    };
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.key === "Escape") {
        setShowShortcuts(false);
      }
    };
    window.addEventListener("pointerdown", onPointerDown);
    window.addEventListener("keydown", onKeyDown);
    return () => {
      window.removeEventListener("pointerdown", onPointerDown);
      window.removeEventListener("keydown", onKeyDown);
    };
  }, [showShortcuts]);

  const [lanes, setLanes] = useState<(TrackMixSetting & { solo: boolean })[]>(() =>
    bundle.audio_tracks.map((t) => ({
      track_index: t.track_index,
      muted: false,
      solo: false,
      gain: 1.0,
      noise_reduction: t.name.toLowerCase().includes("mic"),
    }))
  );

  // HDR Lab Tone-Map Parameters
  const [tonemap, setTonemap] = useState<ToneMapParams>({ ...DEFAULT_TONEMAP });

  // Export & Share Drawer state
  const [tab, setTab] = useState<"discord" | "local" | "youtube">("discord");
  const [keepHdr, setKeepHdr] = useState(clip.is_hdr);
  const [normalizeLoudness, setNormalizeLoudness] = useState(false);
  const [deleteOriginal, setDeleteOriginal] = useState(false);

  // A default from the settings file that is outside what can be typed is brought inside.
  const [discordLimitMb, setDiscordLimitMb] = useState(() =>
    Math.min(
      CUSTOM_SIZE_MAX_MB,
      Math.max(CUSTOM_SIZE_MIN_MB, Math.round(config.upload.default_discord_limit_mb || 10))
    )
  );
  // What is in the "other size" box. Empty while one of the size buttons is the choice.
  const [customSizeText, setCustomSizeText] = useState(() =>
    SIZE_CHOICES_MB.includes(discordLimitMb) ? "" : String(discordLimitMb)
  );
  // The Export tab's choices for an SDR export.
  // The Export tab starts with the choices last made there by hand.
  const [exportQuality, setExportQuality] = useState<ExportQuality>(
    config.export_choices?.quality ?? "balanced"
  );
  const [exportCodec, setExportCodec] = useState<ExportCodec>(
    config.export_choices?.codec ?? "auto"
  );
  const [exportMaxHeight, setExportMaxHeight] = useState<number | null>(
    config.export_choices?.max_height ?? null
  );
  const [exportMaxFps, setExportMaxFps] = useState<number | null>(
    config.export_choices?.max_fps ?? null
  );
  // The preset that was clicked. Shown as active for as long as what it set is in effect.
  const [clickedPresetId, setClickedPresetId] = useState<ExportPreset["id"] | null>(null);
  // Writes to the settings go one after another, so an older choice cannot land last.
  const rememberQueueRef = useRef<Promise<void>>(Promise.resolve());
  // What is kept for next time. A preset is for the export at hand and does not change it.
  const rememberedChoicesRef = useRef<OutputOptions>({
    quality: config.export_choices?.quality ?? "balanced",
    codec: config.export_choices?.codec ?? "auto",
    max_height: config.export_choices?.max_height ?? null,
    max_fps: config.export_choices?.max_fps ?? null,
  });
  const [discordAv1, setDiscordAv1] = useState(config.upload.default_discord_use_av1);
  const [discordPlan, setDiscordPlan] = useState<DiscordFitPlan | null>(null);
  const [av1Supported, setAv1Supported] = useState(true);
  useEffect(() => {
    let active = true;
    invoke<boolean>("supports_av1_export")
      .then((ok) => {
        if (!active || ok) return;
        setAv1Supported(false);
        setDiscordAv1(false);
        setExportCodec((c) => (c === "av1" ? "auto" : c));
      })
      .catch(() => {});
    return () => {
      active = false;
    };
  }, []);
  const [lastExportForClipboard, setLastExportForClipboard] = useState<string | null>(null);
  const [clipboardFailed, setClipboardFailed] = useState(false);
  const [selectedWebhookId, setSelectedWebhookId] = useState(
    config.upload.discord_webhooks[0]?.id ?? ""
  );
  const [lastYouTubeExportPath, setLastYouTubeExportPath] = useState<string | null>(null);

  const [busyLabel, setBusyLabel] = useState<string | null>(null);
  const [progress, setProgress] = useState(0);
  const [statusMsg, setStatusMsg] = useState<string | null>(null);
  // Something the user should know about a finished export that is not an error, e.g. that
  // the tone-mapping fell back to the CPU and looks different. Sent by the host.
  const [exportNotice, setExportNotice] = useState<string | null>(null);
  const [errorMsg, setErrorMsg] = useState<string | null>(null);

  const editOptions: EditOptions = useMemo(
    () => ({
      // The backend fields are unsigned integers: a fractional millisecond makes the whole
      // request fail to deserialize, so round here regardless of where a boundary came from.
      cut_ranges: cutRanges.map((c) => ({
        start_ms: Math.round(c.start_ms),
        end_ms: Math.round(c.end_ms),
      })),
      speed,
      crop,
      audio_fade: audioFade,
      cut_fade: cutFade,
    }),
    [cutRanges, speed, crop, audioFade, cutFade]
  );

  const canSplitAtPlayhead = useMemo(() => {
    const ms = Math.round(currentMs);
    if (ms <= startMs + 150 || ms >= endMs - 150) return false;
    if (cutRanges.some((c) => ms >= c.start_ms && ms <= c.end_ms)) return false;
    if (bladeMarksMs.some((m) => Math.abs(m - ms) < 150)) return false;
    return true;
  }, [currentMs, startMs, endMs, cutRanges, bladeMarksMs]);

  const keptSegments = useMemo(
    () => computeKeptSegmentsClient(startMs, endMs, cutRanges),
    [startMs, endMs, cutRanges]
  );

  const effectiveKeptMs = useMemo(() => {
    const raw = keptSegments.reduce((acc, [s, e]) => acc + (e - s), 0);
    return Math.round(raw / speed);
  }, [keptSegments, speed]);

  // Sub-segments formed by blade split marks inside currently kept segments
  const interactiveSegments = useMemo(() => {
    const segs: Array<{ start: number; end: number }> = [];
    const sortedMarks = [...bladeMarksMs].sort((a, b) => a - b);
    for (const [ks, ke] of keptSegments) {
      let cur = ks;
      for (const m of sortedMarks) {
        if (m > cur + 150 && m < ke - 150) {
          segs.push({ start: cur, end: m });
          cur = m;
        }
      }
      if (ke - cur >= 100) {
        segs.push({ start: cur, end: ke });
      }
    }
    return segs;
  }, [keptSegments, bladeMarksMs]);

  // Non-blocking background hydration: demux audio first, then extract filmstrip sequentially so slow/USB drives aren't thrashed
  useEffect(() => {
    let active = true;
    const loadFilmstrip = () => {
      if (!active || filmstripUrls.length > 0) return;
      invoke<string[]>("prepare_editor_filmstrip", { clipId: clip.id })
        .then((urls) => {
          if (active && urls.length > 0) setFilmstripUrls(urls);
        })
        .catch(() => {});
    };

    if (!audioReady) {
      setHydratingAudio(true);
      invoke<PreparedAudioLane[]>("prepare_editor_audio", { clipId: clip.id })
        .then((loaded) => {
          if (!active) return;
          setAudioTracks(loaded);
          setAudioReady(true);
          setHydratingAudio(false);
          setLanes((prev) =>
            loaded.map((t) => {
              const existing = prev.find((p) => p.track_index === t.track_index);
              return (
                existing ?? {
                  track_index: t.track_index,
                  muted: false,
                  solo: false,
                  gain: 1.0,
                  noise_reduction: t.name.toLowerCase().includes("mic"),
                }
              );
            })
          );
        })
        .catch(() => {
          if (active) setHydratingAudio(false);
        })
        .finally(() => {
          loadFilmstrip();
        });
    } else {
      loadFilmstrip();
    }

    return () => {
      active = false;
    };
  }, [clip.id, audioReady, filmstripUrls.length, reloadRev]);

  useEffect(() => {
    if (
      config.upload.discord_webhooks.length > 0 &&
      !config.upload.discord_webhooks.some((w) => w.id === selectedWebhookId)
    ) {
      setSelectedWebhookId(config.upload.discord_webhooks[0].id);
    }
  }, [config.upload.discord_webhooks, selectedWebhookId]);

  // Pre-encode Discord Auto-Fit estimate
  useEffect(() => {
    let active = true;
    invoke<DiscordFitPlan>("preview_discord_fit_plan", {
      clipId: clip.id,
      startMs: Math.round(startMs),
      endMs: Math.round(endMs),
      limitMb: discordLimitMb,
      useAv1: discordAv1,
      edits: editOptions,
    })
      .then((plan) => {
        if (active) setDiscordPlan(plan);
      })
      .catch(() => {});
    return () => {
      active = false;
    };
  }, [clip.id, startMs, endMs, discordLimitMb, discordAv1, editOptions]);

  // Initialize synchronized Web Audio API multi-track engine once audio tracks are demuxed
  useEffect(() => {
    if (!audioReady || audioTracks.length === 0) return;

    const ctx = new AudioContext();
    audioCtxRef.current = ctx;
    const els: HTMLAudioElement[] = [];
    const gains: GainNode[] = [];

    for (const track of audioTracks) {
      if (!track.audio_url) continue;
      const a = new Audio(track.audio_url);
      a.crossOrigin = "anonymous";
      a.preload = "auto";
      a.playbackRate = speed;
      const src = ctx.createMediaElementSource(a);
      const gain = ctx.createGain();
      src.connect(gain);
      gain.connect(ctx.destination);
      els.push(a);
      gains.push(gain);
    }

    audioElsRef.current = els;
    gainNodesRef.current = gains;

    const v = videoRef.current;
    if (v && !v.paused) {
      for (const a of els) {
        a.currentTime = v.currentTime;
        a.play().catch(() => {});
      }
    }

    return () => {
      for (const a of els) {
        a.pause();
        a.src = "";
      }
      audioElsRef.current = [];
      gainNodesRef.current = [];
      ctx.close().catch(() => {});
    };
  }, [audioReady, audioTracks]);

  // Keep video & audio playback speed synced
  useEffect(() => {
    if (videoRef.current) {
      videoRef.current.playbackRate = speed;
    }
    for (const a of audioElsRef.current) {
      a.playbackRate = speed;
    }
  }, [speed]);

  // Apply real-time Mute / Solo / Gain with smooth de-clicking ramp
  useEffect(() => {
    const ctx = audioCtxRef.current;
    const anySolo = lanes.some((l) => l.solo);
    lanes.forEach((l, i) => {
      const node = gainNodesRef.current[i];
      if (!node) return;
      const active = anySolo ? l.solo && !l.muted : !l.muted;
      const target = active ? l.gain : 0;
      if (ctx) {
        node.gain.setTargetAtTime(target, ctx.currentTime, 0.015);
      } else {
        node.gain.value = target;
      }
    });
  }, [lanes]);

  // Subscribe to Rust export/upload progress events
  useEffect(() => {
    const un1 = listen<number>("export-progress", (e) => setProgress(e.payload));
    const un2 = listen<number>("upload-progress", (e) => setProgress(e.payload));
    const un3 = listen<string>("export-notice", (e) => setExportNotice(e.payload));
    return () => {
      un1.then((f) => f());
      un2.then((f) => f());
      un3.then((f) => f());
    };
  }, []);

  const drawSplitPreviewFrame = useCallback(() => {
    const video = videoRef.current;
    const canvas = canvasRef.current;
    if (!video || !canvas || !splitScreen || !clip.is_hdr) return;
    if (video.readyState < 2 || video.videoWidth === 0 || video.videoHeight === 0) return;

    if (canvas.width !== video.videoWidth || canvas.height !== video.videoHeight) {
      canvas.width = video.videoWidth;
      canvas.height = video.videoHeight;
    }
    const ctx = canvas.getContext("2d");
    if (!ctx) return;
    ctx.drawImage(video, 0, 0, canvas.width, canvas.height);
  }, [splitScreen, clip.is_hdr]);

  const seekTo = useCallback(
    (ms: number) => {
      const clamped = Math.max(0, Math.min(clip.duration_ms, ms));
      setCurrentMs(clamped);
      const sec = clamped / 1000;
      if (videoRef.current) videoRef.current.currentTime = sec;
      for (const a of audioElsRef.current) {
        a.currentTime = sec;
      }
    },
    [clip.duration_ms]
  );

  const cloneSnapshot = useCallback(
    (s: TimelineSnapshot): TimelineSnapshot => ({
      startMs: s.startMs,
      endMs: s.endMs,
      bladeMarksMs: [...s.bladeMarksMs],
      cutRanges: s.cutRanges.map((c) => ({ ...c })),
    }),
    []
  );

  const pushUndoSnapshot = useCallback(
    (customSnap?: TimelineSnapshot) => {
      const snap = cloneSnapshot(customSnap ?? timelineSnapshotRef.current);
      setUndoStack((prev) => [...prev.slice(-39), snap]);
      setRedoStack([]);
    },
    [cloneSnapshot]
  );

  const applyTimelineSnapshot = useCallback(
    (snap: TimelineSnapshot) => {
      setStartMs(snap.startMs);
      setEndMs(snap.endMs);
      setBladeMarksMs([...snap.bladeMarksMs]);
      setCutRanges(snap.cutRanges.map((c) => ({ ...c })));
      setSelectedSegIdx(null);
      if (!playing && videoRef.current && (currentMs < snap.startMs || currentMs > snap.endMs)) {
        seekTo(snap.startMs);
      }
    },
    [playing, currentMs, seekTo]
  );

  const handleUndo = useCallback(() => {
    if (undoStack.length === 0) return;
    const prev = undoStack[undoStack.length - 1];
    const current = cloneSnapshot(timelineSnapshotRef.current);
    setUndoStack((s) => s.slice(0, -1));
    setRedoStack((s) => [...s.slice(-39), current]);
    applyTimelineSnapshot(prev);
  }, [undoStack, cloneSnapshot, applyTimelineSnapshot]);

  const handleRedo = useCallback(() => {
    if (redoStack.length === 0) return;
    const next = redoStack[redoStack.length - 1];
    const current = cloneSnapshot(timelineSnapshotRef.current);
    setRedoStack((s) => s.slice(0, -1));
    setUndoStack((s) => [...s.slice(-39), current]);
    applyTimelineSnapshot(next);
  }, [redoStack, cloneSnapshot, applyTimelineSnapshot]);

  const togglePlay = useCallback(async () => {
    const v = videoRef.current;
    if (!v) return;
    if (skimRafRef.current !== null) {
      cancelAnimationFrame(skimRafRef.current);
      skimRafRef.current = null;
    }
    setSkimMs(null);
    if (audioCtxRef.current?.state === "suspended") {
      await audioCtxRef.current.resume().catch(() => {});
    }
    if (v.paused) {
      let targetMs = currentMs;
      if (targetMs >= endMs - 40 || targetMs < startMs) {
        targetMs = startMs;
      }
      seekTo(targetMs);
      setVideoError(null);
      v.playbackRate = speed;
      try {
        await v.play();
        for (const a of audioElsRef.current) {
          a.playbackRate = speed;
          a.currentTime = v.currentTime;
          a.play().catch(() => {});
        }
        setPlaying(!v.paused);
      } catch {
        setPlaying(!v.paused);
      }
    } else {
      v.pause();
      for (const a of audioElsRef.current) a.pause();
      setPlaying(false);
    }
  }, [currentMs, endMs, startMs, seekTo, speed]);

  // High-precision rAF playhead, cut-range skipping, loop selection & audio drift monitor
  useEffect(() => {
    if (!playing) {
      drawSplitPreviewFrame();
      return;
    }
    let rafId = 0;
    const tick = () => {
      const v = videoRef.current;
      if (v) {
        let ms = v.currentTime * 1000;

        // Skip over any snipped middle cut range seamlessly during preview
        const activeCut = cutRanges.find((c) => ms >= c.start_ms && ms < c.end_ms - 25);
        if (activeCut) {
          const jumpMs = Math.min(endMs, activeCut.end_ms);
          v.currentTime = jumpMs / 1000;
          for (const a of audioElsRef.current) {
            a.currentTime = jumpMs / 1000;
          }
          ms = jumpMs;
        }

        setCurrentMs(ms);
        drawSplitPreviewFrame();

        if (ms >= endMs) {
          if (loopSelection && keptSegments.length > 0) {
            const loopStart = keptSegments[0]?.[0] ?? startMs;
            v.currentTime = loopStart / 1000;
            for (const a of audioElsRef.current) {
              a.currentTime = loopStart / 1000;
            }
            setCurrentMs(loopStart);
          } else {
            v.pause();
            for (const a of audioElsRef.current) a.pause();
            setPlaying(false);
            return;
          }
        }
        if (!v.paused && !videoBuffering) {
          for (const a of audioElsRef.current) {
            if (Math.abs(a.currentTime - v.currentTime) > 0.035) {
              a.currentTime = v.currentTime;
            }
          }
        }
      }
      rafId = requestAnimationFrame(tick);
    };
    rafId = requestAnimationFrame(tick);
    return () => cancelAnimationFrame(rafId);
  }, [
    playing,
    startMs,
    endMs,
    loopSelection,
    cutRanges,
    keptSegments,
    videoBuffering,
    drawSplitPreviewFrame,
    tonemap,
  ]);

  // Redraw split canvas when tonemap sliders change while paused
  useEffect(() => {
    drawSplitPreviewFrame();
  }, [tonemap, splitScreen, currentMs, drawSplitPreviewFrame]);

  // Blade / Snip middle actions
  const handleAddBladeMark = useCallback(() => {
    const ms = Math.round(currentMs);
    if (ms <= startMs + 150 || ms >= endMs - 150) {
      onNotify("Move the playhead inside the kept selection to split with Blade (B).");
      return;
    }
    if (cutRanges.some((c) => ms >= c.start_ms && ms <= c.end_ms)) {
      onNotify("Playhead is inside an already snipped segment.");
      return;
    }
    if (bladeMarksMs.some((m) => Math.abs(m - ms) < 150)) return;
    pushUndoSnapshot();
    setBladeMarksMs((prev) => [...prev, ms].sort((a, b) => a - b));
    setSelectedSegIdx(null);
  }, [currentMs, startMs, endMs, cutRanges, bladeMarksMs, pushUndoSnapshot, onNotify]);

  const handleSnipSegment = useCallback(
    (segIdx: number) => {
      const seg = interactiveSegments[segIdx];
      if (!seg) return;
      if (interactiveSegments.length <= 1) {
        onNotify("At least one kept segment must remain.");
        return;
      }
      pushUndoSnapshot();
      setCutRanges((prev) => [
        ...prev,
        { start_ms: Math.round(seg.start), end_ms: Math.round(seg.end) },
      ]);
      setSelectedSegIdx(null);
    },
    [interactiveSegments, pushUndoSnapshot, onNotify]
  );

  // Single-bind Pro Broadcast Keyboard Shortcuts via ref
  const shortcutStateRef = useRef({
    playing,
    currentMs,
    startMs,
    endMs,
    selectedSegIdx,
    togglePlay,
    seekTo,
    handleAddBladeMark,
    handleSnipSegment,
    handleUndo,
    handleRedo,
    pushUndoSnapshot,
  });
  shortcutStateRef.current = {
    playing,
    currentMs,
    startMs,
    endMs,
    selectedSegIdx,
    togglePlay,
    seekTo,
    handleAddBladeMark,
    handleSnipSegment,
    handleUndo,
    handleRedo,
    pushUndoSnapshot,
  };

  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      const target = e.target as HTMLElement | null;
      const tag = target?.tagName;
      // Settings / Setup Wizard render on top of the editor: no editor shortcut may act on
      // the hidden timeline while one of them is open.
      if (document.querySelector(".modal-box")) return;
      const inputType = tag === "INPUT" ? (target as HTMLInputElement).type : "";
      const isNativeToggle = ["range", "checkbox", "radio"].includes(inputType);
      if (tag === "TEXTAREA" || tag === "SELECT" || (tag === "INPUT" && !isNativeToggle)) return;
      // Sliders and checkboxes keep their own Space / arrow behaviour, but after touching
      // one the rest of the shortcuts (B, I, O, J/K/L, undo) keep working.
      if (isNativeToggle && (e.code === "Space" || e.key.startsWith("Arrow"))) return;
      const s = shortcutStateRef.current;

      if ((e.ctrlKey || e.metaKey) && e.key.toLowerCase() === "z") {
        e.preventDefault();
        if (e.shiftKey) {
          s.handleRedo();
        } else {
          s.handleUndo();
        }
        return;
      }
      if ((e.ctrlKey || e.metaKey) && e.key.toLowerCase() === "y") {
        e.preventDefault();
        s.handleRedo();
        return;
      }

      // Everything below is a bare-key shortcut: Ctrl+B, Ctrl+I, Alt+1... belong to
      // the system or the webview, not to the editor.
      if (e.ctrlKey || e.metaKey || e.altKey) return;

      if (e.code === "Space") {
        if (e.repeat) return;
        e.preventDefault();
        void s.togglePlay();
      } else if ((e.key === "ArrowLeft" || e.key === "ArrowRight") && target?.getAttribute("role") !== "slider") {
        e.preventDefault();
        const step = (e.key === "ArrowRight" ? 1 : -1) * (e.shiftKey ? 5000 : 1000);
        s.seekTo(s.currentMs + step);
      } else if (e.key === "b" || e.key === "B") {
        if (e.repeat) return;
        e.preventDefault();
        s.handleAddBladeMark();
      } else if ((e.key === "Delete" || e.key === "Backspace") && s.selectedSegIdx !== null) {
        e.preventDefault();
        s.handleSnipSegment(s.selectedSegIdx);
      } else if (e.key === "i" || e.key === "I") {
        if (e.repeat) return;
        s.pushUndoSnapshot();
        setStartMs(Math.round(Math.max(0, Math.min(s.currentMs, s.endMs - 250))));
        setSelectedSegIdx(null);
      } else if (e.key === "o" || e.key === "O") {
        if (e.repeat) return;
        s.pushUndoSnapshot();
        setEndMs(Math.round(Math.max(s.currentMs, s.startMs + 250)));
        setSelectedSegIdx(null);
      } else if (e.key === ",") {
        s.seekTo(frameStepTargetMs(s.currentMs, clip.fps, -1));
      } else if (e.key === ".") {
        s.seekTo(frameStepTargetMs(s.currentMs, clip.fps, 1));
      } else if (e.key === "j" || e.key === "J") {
        s.seekTo(s.currentMs - 2000);
      } else if (e.key === "l" || e.key === "L") {
        s.seekTo(s.currentMs + 2000);
      } else if (e.key === "k" || e.key === "K") {
        if (e.repeat) return;
        if (s.playing) void s.togglePlay();
      } else if (["1", "2", "3", "4"].includes(e.key) && !e.repeat) {
        const idx = Number(e.key) - 1;
        setLanes((prev) =>
          prev.map((l, i) => (i === idx ? { ...l, muted: !l.muted } : l))
        );
      }
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [clip.fps]);

  // Dual Peak & Avg Luminance Nit Graph SVG paths
  const nitGraph = useMemo(() => {
    if (!clip.nit_timeline || clip.nit_timeline.length === 0) return null;
    const samples =
      clip.nit_timeline.length === 1
        ? [clip.nit_timeline[0], { ...clip.nit_timeline[0], sec_offset: 1 }]
        : clip.nit_timeline;
    const maxNits = Math.max(1000, ...samples.map((s) => s.peak_nits));
    const n = samples.length - 1;

    const peakPts = samples.map((s, i) => {
      const x = (i / n) * 100;
      const y = 100 - Math.min(96, (s.peak_nits / maxNits) * 92);
      return `${x.toFixed(2)},${y.toFixed(2)}`;
    });
    const avgPts = samples.map((s, i) => {
      const x = (i / n) * 100;
      const y = 100 - Math.min(96, (s.avg_nits / maxNits) * 92);
      return `${x.toFixed(2)},${y.toFixed(2)}`;
    });
    const y203 = 100 - Math.min(96, (203 / maxNits) * 92);
    const y1000 = 100 - Math.min(96, (1000 / maxNits) * 92);

    return {
      peakArea: `M 0,100 L ${peakPts.join(" L ")} L 100,100 Z`,
      peakLine: `M ${peakPts.join(" L ")}`,
      avgLine: `M ${avgPts.join(" L ")}`,
      y203,
      y1000,
    };
  }, [clip.nit_timeline]);

  // Compute SVG Tone-Map Preview parameters
  const svgToneParams = useMemo(() => {
    const peakBoost = Math.pow(203 / Math.max(100, tonemap.target_peak_nits), 0.25);
    const algoGamma =
      tonemap.algorithm === "aces"
        ? 0.92
        : tonemap.algorithm === "mobius"
        ? 1.06
        : 1.0;
    const algoSlope =
      tonemap.algorithm === "aces"
        ? 1.12
        : tonemap.algorithm === "mobius"
        ? 0.96
        : 1.02;
    const slope = Math.max(0.2, tonemap.exposure * tonemap.contrast * peakBoost * algoSlope);
    const intercept = 0.5 * (1 - tonemap.contrast);
    return {
      exponent: algoGamma,
      slope,
      intercept,
      saturation: tonemap.saturation,
    };
  }, [tonemap]);

  const effectiveMixTracks = (): TrackMixSetting[] => {
    const anySolo = lanes.some((l) => l.solo);
    return lanes.map((l) => ({
      track_index: l.track_index,
      muted: anySolo ? !l.solo || l.muted : l.muted,
      gain: l.gain,
      noise_reduction: l.noise_reduction,
    }));
  };

  const handleGenerateProxy = async () => {
    if (generatingProxy) return;
    setGeneratingProxy(true);
    try {
      const proxyUrl = await invoke<string>("generate_hdr_preview_proxy", {
        clipId: clip.id,
      });
      setVideoSrc(proxyUrl);
      setVideoError(null);
    } catch (e) {
      setVideoError(`Preview decode failed: ${e}`);
    } finally {
      setGeneratingProxy(false);
    }
  };

  const handleGrabStillFrame = async () => {
    if (grabbingStill) return;
    setGrabbingStill(true);
    setErrorMsg(null);
    try {
      await invoke("grab_still_frame", {
        clipId: clip.id,
        timestampMs: Math.round(currentMs),
        tonemap,
        crop,
      });
      onNotify(`Copied still frame (${formatTimecode(currentMs)}) to clipboard!`);
      setStatusMsg(`Still frame copied to clipboard (${formatTimecode(currentMs)}).`);
    } catch (e) {
      setErrorMsg(`Grab still frame failed: ${e}`);
    } finally {
      setGrabbingStill(false);
    }
  };

  /** True (and explains why) when the trim range lies entirely inside a removed section. */
  const nothingKept = () => {
    if (keptSegments.length > 0) return false;
    setStatusMsg(null);
    setExportNotice(null);
    setErrorMsg(
      "Nothing is selected: the trim range is entirely inside a removed section. Move a trim handle or undo the last cut."
    );
    return true;
  };

  const handleSaveAsNewClip = async () => {
    if (nothingKept()) return;
    setBusyLabel("Saving Trimmed Clip to Library...");
    setProgress(0);
    setErrorMsg(null);
    setStatusMsg(null);
    setExportNotice(null);
    try {
      const created = await invoke<ClipRecord>("save_trimmed_clip", {
        payload: {
          clip_id: clip.id,
          start_ms: Math.round(startMs),
          end_ms: Math.round(endMs),
          tracks: effectiveMixTracks(),
          edits: editOptions,
          tonemap,
          keep_hdr: keepHdr,
        },
      });
      onClipChanged();
      onNotify(`Saved new clip "${created.title}" (${formatBytes(created.file_size_bytes)})!`);
      setStatusMsg(
        `Added to Library (${formatBytes(created.file_size_bytes)}) -> ${created.file_path}${keyframeLeadInNote(
          created.duration_ms - effectiveKeptMs
        )}`
      );
    } catch (err) {
      setErrorMsg(String(err));
    } finally {
      setBusyLabel(null);
    }
  };

  const handleOverwriteOriginal = async () => {
    setConfirmOverwrite(false);
    if (nothingKept()) return;
    setBusyLabel("Overwriting Original Clip...");
    setProgress(0);
    setErrorMsg(null);
    setStatusMsg(null);
    setExportNotice(null);
    if (playing) {
      videoRef.current?.pause();
      for (const a of audioElsRef.current) a.pause();
      setPlaying(false);
    }
    try {
      const updated = await invoke<ClipRecord>("overwrite_original_clip", {
        payload: {
          clip_id: clip.id,
          start_ms: Math.round(startMs),
          end_ms: Math.round(endMs),
          tracks: effectiveMixTracks(),
          edits: editOptions,
          tonemap,
          keep_hdr: keepHdr,
          normalize_loudness: normalizeLoudness,
        },
      });
      const leadInNote = keyframeLeadInNote(updated.duration_ms - effectiveKeptMs);
      setClip(updated);
      // The file now has freshly numbered audio streams with gains/noise reduction baked in:
      // start the mixer from neutral so nothing is applied twice on the next save or export.
      setAudioTracks([]);
      setLanes(
        updated.tracks.map((t) => ({
          track_index: t.index,
          muted: false,
          solo: false,
          gain: 1.0,
          noise_reduction: false,
        }))
      );
      setStartMs(0);
      setEndMs(updated.duration_ms);
      setCurrentMs(0);
      setBladeMarksMs([]);
      setCutRanges([]);
      setSelectedSegIdx(null);
      setUndoStack([]);
      setRedoStack([]);
      setSpeed(1);
      setCrop(null);
      setAudioFade(false);
      setCutFade(false);
      setAudioReady(false);
      setFilmstripUrls([]);
      autoProxyAttemptedRef.current = false;
      setVideoSrc(`${bundle.video_url.split("?")[0]}?v=${updated.file_size_bytes}_${Date.now()}`);
      setReloadRev((r) => r + 1);
      onClipUpdated(updated);
      onNotify(`Overwrote original clip (${formatBytes(updated.file_size_bytes)})!`);
      setStatusMsg(
        `Original replaced in-place (${formatBytes(updated.file_size_bytes)}).${leadInNote}`
      );
    } catch (err) {
      setErrorMsg(String(err));
    } finally {
      setBusyLabel(null);
    }
  };

  const handleShrinkRecording = async (strength: ShrinkStrength) => {
    setConfirmShrink(false);
    setBusyLabel("Shrinking Recording...");
    setProgress(0);
    setErrorMsg(null);
    setStatusMsg(null);
    setExportNotice(null);
    if (playing) {
      videoRef.current?.pause();
      for (const a of audioElsRef.current) a.pause();
      setPlaying(false);
    }
    try {
      const outcome = await invoke<ShrinkClipOutcome>("shrink_clip", {
        clipId: clip.id,
        strength,
      });
      if (!outcome.shrunk) {
        setStatusMsg(outcome.note ?? "The recording was left as it is.");
        return;
      }
      setClip(outcome.clip);
      // Same footage at the same times: trims, snips, crop, speed and the lane mixer all
      // stay as they are. Only what was made from the old file is loaded again.
      setAudioTracks([]);
      setAudioReady(false);
      setFilmstripUrls([]);
      autoProxyAttemptedRef.current = false;
      setVideoSrc(
        `${bundle.video_url.split("?")[0]}?v=${outcome.clip.file_size_bytes}_${Date.now()}`
      );
      setReloadRev((r) => r + 1);
      onClipUpdated(outcome.clip);
      const saving = shrinkSaving(outcome.before_bytes, outcome.after_bytes);
      onNotify(`Recording shrunk (${saving}).`);
      setStatusMsg(`Recording shrunk: ${saving}.${outcome.note ? ` ${outcome.note}` : ""}`);
    } catch (err) {
      setErrorMsg(String(err));
    } finally {
      setBusyLabel(null);
    }
  };

  const handleRenameSubmit = async () => {
    const trimmed = titleDraft.trim();
    if (!trimmed || trimmed === title) {
      setTitleDraft(title);
      setEditingTitle(false);
      return;
    }
    try {
      await invoke("rename_clip", { clipId: clip.id, title: trimmed });
      setTitle(trimmed);
      setEditingTitle(false);
      onClipChanged();
    } catch (e) {
      setErrorMsg(String(e));
    }
  };

  const handleCancelActiveJob = async () => {
    try {
      await invoke("cancel_active_job");
    } catch (e) {
      setErrorMsg(String(e));
    }
  };

  const handleRetryClipboardCopy = async () => {
    if (!lastExportForClipboard) return;
    setErrorMsg(null);
    try {
      await invoke("copy_exported_file_to_clipboard", {
        filePath: lastExportForClipboard,
      });
      setClipboardFailed(false);
      setStatusMsg(
        `Copied to clipboard (${lastExportForClipboard})! Press Ctrl+V in Discord.`
      );
    } catch (e) {
      setErrorMsg(`Clipboard copy failed: ${e}`);
    }
  };

  const handleLocalExport = async () => {
    if (nothingKept()) return;
    if (
      deleteOriginal &&
      !window.confirm(
        "Delete the original replay after this export?\n\nThe original is removed from the Library and from disk (it does not go to the Recycle Bin). Only the exported file will remain, in the Exports folder."
      )
    ) {
      return;
    }
    setBusyLabel(keepHdr ? "Smart-Cutting Native 10-bit HDR..." : "GPU Tone-Mapping SDR...");
    setProgress(0);
    setErrorMsg(null);
    setStatusMsg(null);
    setExportNotice(null);
    setClipboardFailed(false);
    try {
      const mode =
        keepHdr && clip.is_hdr
          ? { mode: "lossless_hdr" }
          : { mode: "gpu_tone_map_sdr", tonemap, use_av1: false };
      // The HDR export keeps the recording's own picture; the choices are for SDR exports.
      const output: OutputOptions | null =
        keepHdr && clip.is_hdr
          ? null
          : {
              quality: exportQuality,
              codec: exportCodec === "av1" && !av1Supported ? "auto" : exportCodec,
              max_height: exportHeightLimit,
              max_fps: exportFpsLimit,
            };
      const res = await invoke<ExportResult>("export_clip", {
        payload: {
          clip_id: clip.id,
          start_ms: Math.round(startMs),
          end_ms: Math.round(endMs),
          tracks: effectiveMixTracks(),
          mode,
          normalize_loudness: normalizeLoudness,
          delete_original: deleteOriginal,
          edits: editOptions,
          output,
        },
      });
      const requestedStartMs = keptSegments.length > 0 ? keptSegments[0][0] : Math.round(startMs);
      const actualStartMs = res.kept_segments_ms?.[0]?.[0] ?? requestedStartMs;
      // The host keeps the original after a CPU tone-map fallback: the export does not
      // look like the preview, and the original is the only way to redo it.
      const originalKept = deleteOriginal && !!res.tonemap_cpu_fallback;
      const overPresetSize =
        activePreset !== null &&
        presetLimitExceeded(activePreset, 0, res.file_size_bytes) === "size";
      setStatusMsg(
        `Exported (${formatBytes(res.file_size_bytes)}) -> ${res.output_path}${
          res.video_stream_copied ? keyframeLeadInNote(requestedStartMs - actualStartMs) : ""
        }${originalKept ? " — the original clip was not deleted, so you can export it again" : ""}${
          overPresetSize && activePreset
            ? ` — this file is over the size limit. ${activePreset.limitNote} Pick a lower quality or resolution, or a shorter selection.`
            : ""
        }`
      );
      if (deleteOriginal && !originalKept) {
        onClipChanged();
        onBack();
      }
    } catch (err) {
      setErrorMsg(String(err));
    } finally {
      setBusyLabel(null);
    }
  };

  const handleDiscordExport = async (sendWebhook: boolean) => {
    if (nothingKept()) return;
    if (sendWebhook && discordLimitMb > WEBHOOK_MAX_MB) {
      // A webhook has no Nitro: its limit is the server's (at most 100 MB, at boost level
      // 3). Say so now instead of after a full encode and upload.
      setErrorMsg(
        `A Discord webhook never accepts more than ${WEBHOOK_MAX_MB} MB (less on servers without boosts). Pick ${WEBHOOK_MAX_MB} MB or smaller to post directly, or use Copy and paste the clip into Discord yourself.`
      );
      return;
    }
    setBusyLabel(`Fitting into ${discordLimitMb} MB for Discord...`);
    setProgress(0);
    setErrorMsg(null);
    setStatusMsg(null);
    setExportNotice(null);
    setClipboardFailed(false);
    try {
      const res = await invoke<ExportResult>("export_clip", {
        payload: {
          clip_id: clip.id,
          start_ms: Math.round(startMs),
          end_ms: Math.round(endMs),
          tracks: effectiveMixTracks(),
          mode: {
            mode: "discord_auto_fit",
            limit_mb: discordLimitMb,
            use_av1: discordAv1,
            tonemap,
            copy_to_clipboard: !sendWebhook,
          },
          normalize_loudness: normalizeLoudness,
          delete_original: false,
          edits: editOptions,
        },
      });

      if (sendWebhook && selectedWebhookId) {
        setBusyLabel("Uploading to Discord Webhook...");
        const caption = `**${clip.game_name}** · ${formatTimecode(effectiveKeptMs)} (${formatBytes(
          res.file_size_bytes
        )})`;
        await invoke("share_to_discord_webhook", {
          clipId: clip.id,
          webhookId: selectedWebhookId,
          filePath: res.output_path,
          caption,
        });
        setStatusMsg(`Posted to Discord (${formatBytes(res.file_size_bytes)})!`);
        onClipChanged();
      } else if (res.copied_to_clipboard) {
        setLastExportForClipboard(res.output_path);
        setStatusMsg(
          `Ready (${formatBytes(res.file_size_bytes)}) — Copied & saved to LumaClip\\Exports! Press Ctrl+V in Discord.`
        );
      } else {
        setLastExportForClipboard(res.output_path);
        setClipboardFailed(true);
        setErrorMsg(
          `Exported (${formatBytes(
            res.file_size_bytes
          )}), but Windows clipboard copy was blocked by another app. Click "Retry Clipboard Copy" below.`
        );
      }
    } catch (err) {
      setErrorMsg(String(err));
    } finally {
      setBusyLabel(null);
    }
  };

  const handleExportForYouTube = async () => {
    if (nothingKept()) return;
    setBusyLabel(
      clip.is_hdr ? "Exporting Native 10-bit HDR for YouTube..." : "Exporting MP4 for YouTube..."
    );
    setProgress(0);
    setErrorMsg(null);
    setStatusMsg(null);
    setExportNotice(null);
    setClipboardFailed(false);
    try {
      const exp = await invoke<ExportResult>("export_clip", {
        payload: {
          clip_id: clip.id,
          start_ms: Math.round(startMs),
          end_ms: Math.round(endMs),
          tracks: effectiveMixTracks(),
          mode: { mode: "lossless_hdr" },
          normalize_loudness: normalizeLoudness,
          delete_original: false,
          edits: editOptions,
        },
      });
      setLastYouTubeExportPath(exp.output_path);
      setLastExportForClipboard(exp.output_path);

      let copied = false;
      try {
        await invoke("copy_exported_file_to_clipboard", {
          filePath: exp.output_path,
        });
        copied = true;
      } catch {
        setClipboardFailed(true);
      }

      await invoke("open_youtube_studio");

      const requestedStartMs = keptSegments.length > 0 ? keptSegments[0][0] : Math.round(startMs);
      const actualStartMs = exp.kept_segments_ms?.[0]?.[0] ?? requestedStartMs;
      const leadIn = exp.video_stream_copied
        ? keyframeLeadInNote(requestedStartMs - actualStartMs)
        : "";
      setStatusMsg(
        copied
          ? `Exported (${formatBytes(exp.file_size_bytes)}) & copied to clipboard — press Ctrl+V or drop the file into YouTube Studio.${leadIn}`
          : `Exported (${formatBytes(exp.file_size_bytes)}) -> ${exp.output_path} — drop it into YouTube Studio (or click Reveal Exported File).${leadIn}`
      );
      onNotify("Export ready — YouTube Studio opened in browser.");
    } catch (err) {
      setErrorMsg(String(err));
    } finally {
      setBusyLabel(null);
    }
  };

  const timelineFracFromClientX = (clientX: number): number => {
    const el = timelineRef.current;
    if (!el) return 0;
    const rect = el.getBoundingClientRect();
    return Math.max(0, Math.min(1, (clientX - rect.left) / Math.max(1, rect.width)));
  };

  const handleTimelinePointerDown = (e: React.PointerEvent<HTMLDivElement>) => {
    if (e.button !== 0) return;
    e.currentTarget.setPointerCapture(e.pointerId);
    const ms = timelineFracFromClientX(e.clientX) * clip.duration_ms;
    seekTo(ms);
    if (interactiveSegments.length > 1) {
      const hitIdx = interactiveSegments.findIndex((s) => ms >= s.start && ms <= s.end);
      setSelectedSegIdx(hitIdx >= 0 ? hitIdx : null);
    } else {
      setSelectedSegIdx(null);
    }
  };

  const handleTimelinePointerMove = (e: React.PointerEvent<HTMLDivElement>) => {
    const frac = timelineFracFromClientX(e.clientX);
    const ms = Math.round(frac * clip.duration_ms);
    setSkimMs(ms);

    if (e.buttons === 1 && e.currentTarget.hasPointerCapture(e.pointerId)) {
      seekTo(ms);
    } else if (!playing && videoRef.current) {
      // Hover skimming live preview while paused (throttled & skipped if already seeking)
      if (skimRafRef.current !== null) cancelAnimationFrame(skimRafRef.current);
      skimRafRef.current = requestAnimationFrame(() => {
        const v = videoRef.current;
        const now = performance.now();
        if (v && !playing && !v.seeking && now - lastSkimSeekAtRef.current >= 110) {
          lastSkimSeekAtRef.current = now;
          v.currentTime = ms / 1000;
        }
      });
    }

    if (clip.nit_timeline && clip.nit_timeline.length > 0) {
      const idx = Math.min(
        clip.nit_timeline.length - 1,
        Math.max(0, Math.floor(frac * clip.nit_timeline.length))
      );
      const s = clip.nit_timeline[idx];
      setHoverNit({ sec: s.sec_offset, peak: s.peak_nits, avg: s.avg_nits });
    }
  };

  const handleTimelinePointerLeave = () => {
    setHoverNit(null);
    setSkimMs(null);
    if (skimRafRef.current !== null) {
      cancelAnimationFrame(skimRafRef.current);
      skimRafRef.current = null;
    }
    if (!playing && videoRef.current) {
      videoRef.current.currentTime = currentMs / 1000;
    }
  };

  const startDragHandle = (which: "in" | "out", e: React.PointerEvent<HTMLButtonElement>) => {
    e.stopPropagation();
    if (e.button !== 0) return;
    e.currentTarget.setPointerCapture(e.pointerId);
    handleDragSnapRef.current = {
      snap: cloneSnapshot(timelineSnapshotRef.current),
      pushed: false,
    };
  };

  const moveDragHandle = (which: "in" | "out", e: React.PointerEvent<HTMLButtonElement>) => {
    if (!e.currentTarget.hasPointerCapture(e.pointerId)) return;
    e.stopPropagation();
    const targetMs = Math.round(timelineFracFromClientX(e.clientX) * clip.duration_ms);
    setSelectedSegIdx(null);
    if (which === "in") {
      const clamped = Math.max(0, Math.min(targetMs, endMs - 250));
      if (clamped !== startMs && handleDragSnapRef.current && !handleDragSnapRef.current.pushed) {
        pushUndoSnapshot(handleDragSnapRef.current.snap);
        handleDragSnapRef.current.pushed = true;
      }
      setStartMs(clamped);
      if (!playing && videoRef.current) {
        videoRef.current.currentTime = clamped / 1000;
      }
    } else {
      const clamped = Math.min(clip.duration_ms, Math.max(targetMs, startMs + 250));
      if (clamped !== endMs && handleDragSnapRef.current && !handleDragSnapRef.current.pushed) {
        pushUndoSnapshot(handleDragSnapRef.current.snap);
        handleDragSnapRef.current.pushed = true;
      }
      setEndMs(clamped);
      if (!playing && videoRef.current) {
        videoRef.current.currentTime = clamped / 1000;
      }
    }
  };

  const endDragHandle = () => {
    handleDragSnapRef.current = null;
  };

  const startSlipDrag = (e: React.PointerEvent<HTMLButtonElement>) => {
    e.stopPropagation();
    if (e.button !== 0) return;
    e.currentTarget.setPointerCapture(e.pointerId);
    slipDragRef.current = {
      originClientX: e.clientX,
      snap: cloneSnapshot(timelineSnapshotRef.current),
      pushed: false,
    };
  };

  const moveSlipDrag = (e: React.PointerEvent<HTMLButtonElement>) => {
    const slip = slipDragRef.current;
    if (!slip || !e.currentTarget.hasPointerCapture(e.pointerId)) return;
    e.stopPropagation();
    const el = timelineRef.current;
    if (!el) return;
    const width = Math.max(1, el.getBoundingClientRect().width);
    const rawDeltaMs = Math.round(((e.clientX - slip.originClientX) / width) * clip.duration_ms);
    const deltaMs = Math.max(
      -slip.snap.startMs,
      Math.min(clip.duration_ms - slip.snap.endMs, rawDeltaMs)
    );
    if (deltaMs !== 0 && !slip.pushed) {
      pushUndoSnapshot(slip.snap);
      slip.pushed = true;
    }
    const nextStart = slip.snap.startMs + deltaMs;
    const nextEnd = slip.snap.endMs + deltaMs;
    setStartMs(nextStart);
    setEndMs(nextEnd);
    setBladeMarksMs(slip.snap.bladeMarksMs.map((m) => m + deltaMs));
    setCutRanges(
      slip.snap.cutRanges.map((c) => ({
        start_ms: c.start_ms + deltaMs,
        end_ms: c.end_ms + deltaMs,
      }))
    );
    if (!playing && videoRef.current) {
      videoRef.current.currentTime = nextStart / 1000;
    }
  };

  const endSlipDrag = () => {
    slipDragRef.current = null;
  };

  const aspectRatio = `${Math.max(1, clip.width)} / ${Math.max(1, clip.height)}`;
  const cropBoxPct = useMemo(
    () => computeCropOverlayPct(clip.width, clip.height, crop),
    [clip.width, clip.height, crop]
  );
  // The picture an SDR export starts from (after the crop) and ends up with.
  const cropRatioOf = (aspect: AspectPreset) =>
    ASPECT_OPTIONS.find((o) => o.id === aspect)?.ratio ?? null;
  const cropRatio = cropRatioOf(crop?.aspect ?? "original");
  const exportSrc = exportCropSize(clip.width, clip.height, cropRatio);
  // The crop's ratio, when the crop changes the picture: what a scaled export is shaped to.
  const exportCropRatio = cropApplies(clip.width, clip.height, cropRatio) ? cropRatio : null;
  const exportSrcWidth = exportSrc.width;
  const exportSrcHeight = exportSrc.height;
  const exportUpright = exportSrcHeight > exportSrcWidth;
  const exportResolutions = resolutionChoices(exportSrcWidth, exportSrcHeight, exportCropRatio);
  // A limit that does nothing for this picture (it is already smaller, or the limit was
  // picked for a picture of another shape) counts as none.
  const exportHeightLimit = limitAmong(
    exportMaxHeight,
    exportResolutions.map((r) => r.maxHeight)
  );
  const exportFpsChoices = smallerChoices([60, 30], clip.fps);
  const exportFpsLimit = limitAmong(exportMaxFps, exportFpsChoices);
  const exportSize = exportPictureSize(
    exportSrcWidth,
    exportSrcHeight,
    exportHeightLimit,
    exportCropRatio
  );
  const exportIsSdr = !(keepHdr && clip.is_hdr);
  const exportPresets = EXPORT_PRESETS.filter((p) => clip.is_hdr || !p.hdrClipsOnly);
  const clickedPreset = exportPresets.find((p) => p.id === clickedPresetId) ?? null;
  const activePreset =
    clickedPreset !== null &&
    presetInEffect(
      clickedPreset,
      {
        quality: exportQuality,
        codec: exportCodec === "av1" && !av1Supported ? "auto" : exportCodec,
        max_height: exportMaxHeight,
        max_fps: exportMaxFps,
      },
      crop?.aspect ?? "original",
      exportUpright,
      exportIsSdr
    )
      ? clickedPreset
      : null;
  const presetOverLength =
    activePreset !== null &&
    presetLimitExceeded(activePreset, effectiveKeptMs / 1000, null) === "length";

  /** A choice made by hand: it applies now and is where the Export tab starts next time. */
  const chooseByHand = (patch: Partial<OutputOptions>) => {
    if (patch.quality !== undefined) setExportQuality(patch.quality);
    if (patch.codec !== undefined) setExportCodec(patch.codec);
    if (patch.max_height !== undefined) setExportMaxHeight(patch.max_height);
    if (patch.max_fps !== undefined) setExportMaxFps(patch.max_fps);
    setClickedPresetId(null);
    const next = { ...rememberedChoicesRef.current, ...patch };
    rememberedChoicesRef.current = next;
    rememberQueueRef.current = rememberQueueRef.current.then(() =>
      invoke<OutputOptions>("remember_export_choices", { choices: next })
        .then(onExportChoicesRemembered)
        // Not being able to remember a choice is no reason to interrupt an export.
        .catch((e) => console.warn("Could not remember the export choices:", e))
    );
  };

  /** Sets the Export tab up for one place a clip is posted. Nothing is remembered. */
  const applyPreset = (preset: ExportPreset) => {
    const aspect = preset.crop ?? crop?.aspect ?? "original";
    if (preset.crop !== null && crop?.aspect !== preset.crop) {
      setCrop({ aspect: preset.crop, pan_x: crop?.pan_x ?? 0.5, pan_y: crop?.pan_y ?? 0.5 });
    }
    const after = exportCropSize(clip.width, clip.height, cropRatioOf(aspect));
    const choices = presetChoices(preset, after.height > after.width);
    setExportQuality(choices.quality);
    setExportCodec(choices.codec);
    setExportMaxHeight(choices.max_height);
    setExportMaxFps(choices.max_fps);
    setKeepHdr(false);
    setClickedPresetId(preset.id);
  };
  const exportTooBigForH264 =
    Math.max(exportSize.width, exportSize.height) > H264_MAX_DIMENSION;
  const discordOverWarning =
    discordPlan && discordPlan.estimated_size_bytes > discordLimitMb * 1_000_000 * 0.96;
  const discordTooLong = discordPlan?.fits_limit === false;

  return (
    <div className="editor-layout">
      {/* Live SVG Tone-Map Shader Filter for HDR Lab */}
      <svg width="0" height="0" style={{ position: "absolute" }} aria-hidden="true">
        <defs>
          <filter id={svgFilterId} colorInterpolationFilters="sRGB">
            <feColorMatrix type="saturate" values={svgToneParams.saturation.toFixed(3)} />
            <feComponentTransfer>
              <feFuncR
                type="gamma"
                amplitude={svgToneParams.slope.toFixed(3)}
                exponent={svgToneParams.exponent.toFixed(3)}
                offset={svgToneParams.intercept.toFixed(3)}
              />
              <feFuncG
                type="gamma"
                amplitude={svgToneParams.slope.toFixed(3)}
                exponent={svgToneParams.exponent.toFixed(3)}
                offset={svgToneParams.intercept.toFixed(3)}
              />
              <feFuncB
                type="gamma"
                amplitude={svgToneParams.slope.toFixed(3)}
                exponent={svgToneParams.exponent.toFixed(3)}
                offset={svgToneParams.intercept.toFixed(3)}
              />
            </feComponentTransfer>
          </filter>
        </defs>
      </svg>

      <div className="editor-center">
        {/* Editor Sub-Header */}
        <div className="editor-header">
          <div style={{ display: "flex", alignItems: "center", gap: 10, minWidth: 0 }}>
            <button
              type="button"
              className="btn"
              onClick={() => {
                if (busyLabel) {
                  setConfirmBackWhileBusy(true);
                } else {
                  onBack();
                }
              }}
            >
              <ArrowLeft size={13} /> Library
            </button>

            {editingTitle ? (
              <div style={{ display: "flex", alignItems: "center", gap: 5 }}>
                <input
                  type="text"
                  value={titleDraft}
                  autoFocus
                  onChange={(e) => setTitleDraft(e.target.value)}
                  onKeyDown={(e) => {
                    if (e.key === "Enter") handleRenameSubmit();
                    if (e.key === "Escape") {
                      setTitleDraft(title);
                      setEditingTitle(false);
                    }
                  }}
                />
                <button type="button" className="btn btn-primary" onClick={handleRenameSubmit}>
                  Save
                </button>
                <button
                  type="button"
                  className="btn btn-icon"
                  aria-label="Cancel rename"
                  onClick={() => {
                    setTitleDraft(title);
                    setEditingTitle(false);
                  }}
                >
                  <X size={13} />
                </button>
              </div>
            ) : (
              <div style={{ display: "flex", alignItems: "center", gap: 6, minWidth: 0 }}>
                <strong className="selectable telemetry-truncate" style={{ fontSize: 13.5 }}>
                  {title}
                </strong>
                <button
                  type="button"
                  className="btn btn-icon"
                  style={{ minWidth: 24, minHeight: 24, padding: 3 }}
                  title="Rename clip"
                  aria-label="Rename clip"
                  onClick={() => {
                    setTitleDraft(title);
                    setEditingTitle(true);
                  }}
                >
                  <Pencil size={12} />
                </button>
              </div>
            )}

            {clip.is_hdr ? (
              <span className="pill pill-hdr">
                HDR 10-BIT · PEAK {clip.hdr_stats.max_cll} NITS
              </span>
            ) : (
              <span className="pill pill-sdr">SDR 10-BIT</span>
            )}
          </div>
          <div className="mono" style={{ fontSize: 11.5, color: "var(--text-secondary)", flexShrink: 0 }}>
            {clip.width}x{clip.height}@{clip.fps} · {clip.codec === "hevc10_bit" ? "HEVC" : clip.codec === "h264" ? "H.264" : "AV1"} ·{" "}
            {formatBytes(clip.file_size_bytes)}
          </div>
        </div>

        {confirmBackWhileBusy && (
          <div className="delete-confirm-bar" style={{ padding: "8px 14px" }}>
            <span>Export/upload is currently running. Cancel active job and return to Library?</span>
            <div style={{ display: "flex", gap: 6 }}>
              <button
                type="button"
                className="btn"
                onClick={() => setConfirmBackWhileBusy(false)}
              >
                Keep Working
              </button>
              <button
                type="button"
                className="btn btn-danger"
                onClick={async () => {
                  await handleCancelActiveJob();
                  setConfirmBackWhileBusy(false);
                  onBack();
                }}
              >
                Cancel Job & Exit
              </button>
            </div>
          </div>
        )}

        {/* Video Monitor + Live Dual-Layer HDR Lab Split-Screen + Draggable Crop Overlay */}
        <div className="monitor-stage">
          <div
            ref={videoWrapRef}
            className="video-frame-wrap"
            style={{ aspectRatio }}
          >
            <video
              ref={videoRef}
              className="video-el"
              src={videoSrc}
              muted={audioReady}
              playsInline
              style={{
                filter: !splitScreen && clip.is_hdr ? `url(#${svgFilterId})` : undefined,
              }}
              onLoadedData={() => {
                setVideoError(null);
                if (videoRef.current) {
                  videoRef.current.playbackRate = speed;
                }
                drawSplitPreviewFrame();
              }}
              onPlay={() => setPlaying(true)}
              onPause={() => {
                for (const a of audioElsRef.current) a.pause();
                setPlaying(false);
              }}
              onSeeked={() => drawSplitPreviewFrame()}
              onWaiting={() => {
                setVideoBuffering(true);
                for (const a of audioElsRef.current) a.pause();
              }}
              onPlaying={() => {
                setVideoBuffering(false);
                const v = videoRef.current;
                if (v && playing) {
                  for (const a of audioElsRef.current) {
                    a.currentTime = v.currentTime;
                    a.play().catch(() => {});
                  }
                }
              }}
              onEnded={() => {
                if (loopSelection) {
                  const loopStart = keptSegments[0]?.[0] ?? startMs;
                  seekTo(loopStart);
                  videoRef.current?.play().catch(() => {});
                } else {
                  for (const a of audioElsRef.current) a.pause();
                  setPlaying(false);
                }
              }}
              onError={() => {
                for (const a of audioElsRef.current) a.pause();
                setPlaying(false);
                setVideoBuffering(false);
                if (!autoProxyAttemptedRef.current && videoSrc.includes("/video/")) {
                  autoProxyAttemptedRef.current = true;
                  handleGenerateProxy();
                } else {
                  setVideoError("Preview video failed to load or decode.");
                }
              }}
            />

            {cropBoxPct && crop && (
              <div className="crop-overlay-root">
                <div
                  className="crop-frame"
                  style={{
                    left: `${cropBoxPct.leftPct}%`,
                    top: `${cropBoxPct.topPct}%`,
                    width: `${cropBoxPct.widthPct}%`,
                    height: `${cropBoxPct.heightPct}%`,
                  }}
                  title="Drag to pan crop window"
                  onPointerDown={(e) => {
                    e.stopPropagation();
                    e.currentTarget.setPointerCapture(e.pointerId);
                  }}
                  onPointerMove={(e) => {
                    if (!e.currentTarget.hasPointerCapture(e.pointerId)) return;
                    const wrap = videoWrapRef.current;
                    if (!wrap) return;
                    const rect = wrap.getBoundingClientRect();
                    const availX = Math.max(1, ((100 - cropBoxPct.widthPct) / 100) * rect.width);
                    const availY = Math.max(1, ((100 - cropBoxPct.heightPct) / 100) * rect.height);
                    setCrop((prev) =>
                      prev
                        ? {
                            ...prev,
                            pan_x: Math.max(0, Math.min(1, prev.pan_x + e.movementX / availX)),
                            pan_y: Math.max(0, Math.min(1, prev.pan_y + e.movementY / availY)),
                          }
                        : prev
                    );
                  }}
                >
                  <div className="crop-thirds-h" />
                  <div className="crop-thirds-v" />
                  <span className="crop-badge mono">
                    {ASPECT_OPTIONS.find((o) => o.id === crop.aspect)?.label} · Drag to Pan
                  </span>
                </div>
              </div>
            )}

            {clip.is_hdr && splitScreen && (
              <>
                <canvas
                  ref={canvasRef}
                  aria-hidden="true"
                  style={{
                    position: "absolute",
                    inset: 0,
                    width: "100%",
                    height: "100%",
                    objectFit: "contain",
                    pointerEvents: "none",
                    clipPath: `inset(0 0 0 ${curtainPct}%)`,
                    filter: `url(#${svgFilterId})`,
                    zIndex: 2,
                  }}
                />
                <button
                  type="button"
                  role="slider"
                  aria-label="HDR split comparison curtain"
                  aria-valuemin={5}
                  aria-valuemax={95}
                  aria-valuenow={Math.round(curtainPct)}
                  className="curtain-divider-hit"
                  style={{ left: `${curtainPct}%` }}
                  onPointerDown={(e) => {
                    e.currentTarget.setPointerCapture(e.pointerId);
                  }}
                  onPointerMove={(e) => {
                    if (!e.currentTarget.hasPointerCapture(e.pointerId)) return;
                    const rect = videoWrapRef.current?.getBoundingClientRect();
                    if (!rect) return;
                    const pct = ((e.clientX - rect.left) / Math.max(1, rect.width)) * 100;
                    setCurtainPct(Math.max(5, Math.min(95, pct)));
                  }}
                  onKeyDown={(e) => {
                    if (e.key === "ArrowLeft") {
                      e.preventDefault();
                      setCurtainPct((p) => Math.max(5, p - 2));
                    } else if (e.key === "ArrowRight") {
                      e.preventDefault();
                      setCurtainPct((p) => Math.min(95, p + 2));
                    }
                  }}
                >
                  <span className="curtain-divider-line" />
                  <span className="curtain-divider-grip">↔</span>
                </button>
                <div className="curtain-badge" style={{ left: 10, color: "#94a3b8" }}>
                  ORIGINAL
                </div>
                <div className="curtain-badge" style={{ right: 10, color: "var(--accent-amber)" }}>
                  {tonemap.algorithm.toUpperCase()} · {Math.round(tonemap.target_peak_nits)} NITS
                </div>
              </>
            )}

            {(videoBuffering || generatingProxy || videoError) && (
              <div className="video-overlay-banner">
                {videoError ??
                  (generatingProxy
                    ? "Generating hardware-decoded HDR preview proxy..."
                    : "Buffering preview...")}
              </div>
            )}
          </div>
        </div>

        {/* Transport Bar + Quick Editing Extras + Front-and-Center Trim Save Actions */}
        <div className="transport-bar">
          <div style={{ display: "flex", alignItems: "center", gap: 6, flexWrap: "wrap" }}>
            <button
              type="button"
              className="btn btn-primary"
              onClick={(e) => {
                e.currentTarget.blur();
                void togglePlay();
              }}
            >
              {playing ? <Pause size={13} /> : <Play size={13} />}
              {playing ? "Pause" : "Play"}
            </button>
            <button
              type="button"
              className="btn btn-icon"
              title="Step Back 1 Frame (,)"
              aria-label="Step back 1 frame"
              onClick={(e) => {
                e.currentTarget.blur();
                seekTo(frameStepTargetMs(currentMs, clip.fps, -1));
              }}
            >
              <ChevronLeft size={14} />
            </button>
            <button
              type="button"
              className="btn btn-icon"
              title="Step Forward 1 Frame (.)"
              aria-label="Step forward 1 frame"
              onClick={(e) => {
                e.currentTarget.blur();
                seekTo(frameStepTargetMs(currentMs, clip.fps, 1));
              }}
            >
              <ChevronRight size={14} />
            </button>
            <button
              type="button"
              className={`btn ${loopSelection ? "btn-active-cyan" : ""}`}
              title="Loop kept selection during playback"
              aria-pressed={loopSelection}
              onClick={(e) => {
                e.currentTarget.blur();
                setLoopSelection((l) => !l);
              }}
            >
              <Repeat size={12} /> Loop
            </button>

            <span className="transport-sep" />

            <button
              type="button"
              className="btn"
              disabled={!canSplitAtPlayhead}
              title={
                canSplitAtPlayhead
                  ? "Split the clip at the white playhead line (B) to remove a section and stitch the rest together"
                  : "Move the playhead inside a kept section to split"
              }
              onClick={(e) => {
                e.currentTarget.blur();
                handleAddBladeMark();
              }}
            >
              <Scissors size={12} /> Split Here (B)
            </button>

            <button
              type="button"
              className="btn btn-icon"
              disabled={undoStack.length === 0}
              title="Undo timeline edit (Ctrl+Z)"
              aria-label="Undo timeline edit"
              onClick={(e) => {
                e.currentTarget.blur();
                handleUndo();
              }}
            >
              <Undo2 size={13} />
            </button>
            <button
              type="button"
              className="btn btn-icon"
              disabled={redoStack.length === 0}
              title="Redo timeline edit (Ctrl+Y)"
              aria-label="Redo timeline edit"
              onClick={(e) => {
                e.currentTarget.blur();
                handleRedo();
              }}
            >
              <Redo2 size={13} />
            </button>

            {/* Quick Speed Toggle */}
            <div className="segmented-pills" role="group" aria-label="Playback speed">
              <Gauge size={12} color="var(--text-muted)" style={{ margin: "0 4px" }} />
              {([0.5, 1, 2] as const).map((sp) => (
                <button
                  key={sp}
                  type="button"
                  className={`seg-pill ${speed === sp ? "active" : ""}`}
                  onClick={() => setSpeed(sp)}
                >
                  {sp}×
                </button>
              ))}
            </div>

            {/* 1-Click Crop / Aspect Presets */}
            <div className="segmented-pills" role="group" aria-label="Aspect crop preset">
              <Crop size={12} color="var(--text-muted)" style={{ margin: "0 4px" }} />
              {ASPECT_OPTIONS.map((opt) => {
                const active = (crop?.aspect ?? "original") === opt.id;
                return (
                  <button
                    key={opt.id}
                    type="button"
                    className={`seg-pill ${active ? "active" : ""}`}
                    onClick={() =>
                      setCrop(
                        opt.id === "original"
                          ? null
                          : { aspect: opt.id, pan_x: crop?.pan_x ?? 0.5, pan_y: crop?.pan_y ?? 0.5 }
                      )
                    }
                  >
                    {opt.label}
                  </button>
                );
              })}
            </div>

            {/* 0.3s Audio Fade In/Out */}
            <button
              type="button"
              className={`btn ${audioFade ? "btn-active-cyan" : ""}`}
              title="Apply smooth 0.3s audio fade in & fade out on save/export"
              aria-pressed={audioFade}
              onClick={() => setAudioFade((f) => !f)}
            >
              <Volume2 size={12} /> 0.3s Fade
            </button>

            {/* Grab Still Frame to Clipboard */}
            <button
              type="button"
              className="btn"
              disabled={grabbingStill}
              title="Copy the paused frame as PNG to Windows clipboard"
              onClick={handleGrabStillFrame}
            >
              <Camera size={12} /> {grabbingStill ? "Copying..." : "Grab Still"}
            </button>

            {clip.is_hdr && (
              <button
                type="button"
                className={`btn ${splitScreen ? "btn-amber" : ""}`}
                onClick={(e) => {
                  e.currentTarget.blur();
                  setSplitScreen((s) => !s);
                }}
              >
                <Sliders size={12} /> HDR Lab Split
              </button>
            )}
          </div>

          {/* Front-and-Center Trim Save Actions + Timecode */}
          <div style={{ display: "flex", alignItems: "center", gap: 8, flexWrap: "wrap" }}>
            <div className="mono" style={{ fontSize: 12 }}>
              <span style={{ color: "var(--text-primary)" }}>{formatTimecode(currentMs)}</span>
              <span style={{ color: "var(--text-muted)" }}> / {formatTimecode(clip.duration_ms)}</span>
            </div>

            <div className="shortcuts-anchor" ref={shortcutsRef}>
              <button
                type="button"
                className={`btn btn-icon ${showShortcuts ? "btn-active-cyan" : ""}`}
                title="Keyboard Shortcuts"
                aria-label="Keyboard shortcuts"
                aria-expanded={showShortcuts}
                onClick={(e) => {
                  e.currentTarget.blur();
                  setShowShortcuts((v) => !v);
                }}
              >
                <Keyboard size={13} />
              </button>
              {showShortcuts && (
                <div className="shortcuts-popover" role="dialog" aria-label="Editor keyboard shortcuts">
                  <div style={{ fontSize: 11.5, fontWeight: 700, color: "var(--text-primary)", marginBottom: 2 }}>
                    Timeline Shortcuts
                  </div>
                  <div className="shortcuts-row"><span>Play / Pause</span><span className="shortcuts-kbd">Space</span></div>
                  <div className="shortcuts-row"><span>Seek ±1s (Shift ±5s)</span><span className="shortcuts-kbd">← / →</span></div>
                  <div className="shortcuts-row"><span>Step 1 Frame</span><span className="shortcuts-kbd">, / .</span></div>
                  <div className="shortcuts-row"><span>Set Trim In / Out</span><span className="shortcuts-kbd">I / O</span></div>
                  <div className="shortcuts-row"><span>Split Here / Remove</span><span className="shortcuts-kbd">B / Del</span></div>
                  <div className="shortcuts-row"><span>Undo / Redo</span><span className="shortcuts-kbd">Ctrl+Z / Y</span></div>
                  <div className="shortcuts-row"><span>Mute Track 1–4</span><span className="shortcuts-kbd">1 – 4</span></div>
                </div>
              )}
            </div>

            <button
              type="button"
              className="btn btn-primary"
              disabled={!!busyLabel}
              title="Save trimmed & edited clip as a new item in your Clip Library. A plain trim is instant and lossless, and starts on the nearest keyframe (up to 3 s before your in-point); adding a snip, crop or speed change re-encodes frame-accurately. Audio lanes are kept as they are: Normalize Audio Loudness applies to exports only."
              onClick={handleSaveAsNewClip}
            >
              <Save size={13} /> Save as New Clip
            </button>
            {confirmOverwrite ? (
              <div
                role="alertdialog"
                aria-label="Confirm overwrite original"
                style={{
                  display: "inline-flex",
                  alignItems: "center",
                  gap: 6,
                  padding: "3px 4px 3px 10px",
                  borderRadius: 6,
                  border: "1px solid rgba(251, 113, 133, 0.72)",
                  background: "rgba(127, 29, 29, 0.45)",
                  boxShadow: "0 0 0 1px rgba(251, 113, 133, 0.2)",
                }}
              >
                <span
                  style={{ fontSize: 11.5, fontWeight: 600, color: "#fecdd3" }}
                  title="This cannot be undone. Muted audio lanes are removed and lane volume / noise reduction are baked into the file. HDR is always kept; Export-tab options (Preserve HDR, Normalize Loudness) do not apply here."
                >
                  Replace original ({formatTimecode(effectiveKeptMs)} kept
                  {lanes.some((l) => l.muted || (lanes.some((x) => x.solo) && !l.solo))
                    ? ", muted lanes removed"
                    : ""}
                  )? Can't be undone.
                </span>
                <button
                  type="button"
                  className="btn btn-danger"
                  disabled={!!busyLabel}
                  onClick={handleOverwriteOriginal}
                >
                  Confirm Overwrite
                </button>
                <button
                  type="button"
                  className="btn"
                  onClick={() => setConfirmOverwrite(false)}
                >
                  Cancel
                </button>
              </div>
            ) : (
              <button
                type="button"
                className="btn btn-amber"
                disabled={!!busyLabel}
                title="Replace the raw replay file on disk with your trimmed edit to save space. Keeps HDR and separate audio lanes; muted lanes are removed. Cannot be undone."
                onClick={() => {
                  setConfirmShrink(false);
                  setConfirmOverwrite(true);
                }}
              >
                <Scissors size={13} /> Overwrite Original
              </button>
            )}
            {confirmShrink ? (
              <div
                role="alertdialog"
                aria-label="Confirm shrink recording"
                style={{
                  display: "inline-flex",
                  alignItems: "center",
                  gap: 6,
                  padding: "3px 4px 3px 10px",
                  borderRadius: 6,
                  border: "1px solid rgba(251, 113, 133, 0.72)",
                  background: "rgba(127, 29, 29, 0.45)",
                  boxShadow: "0 0 0 1px rgba(251, 113, 133, 0.2)",
                }}
              >
                <span
                  style={{ fontSize: 11.5, fontWeight: 600, color: "#fecdd3" }}
                  title={SHRINK_HELP}
                >
                  Shrink the whole recording ({formatBytes(clip.file_size_bytes)})? Edits here are
                  not applied. Can't be undone.
                </span>
                <button
                  type="button"
                  className="btn btn-danger"
                  disabled={!!busyLabel}
                  title="Aims for about 70% of the size it is now. The picture loses some detail."
                  onClick={() => handleShrinkRecording("light")}
                >
                  About 30% smaller
                </button>
                <button
                  type="button"
                  className="btn btn-danger"
                  disabled={!!busyLabel}
                  title="Aims for about half the size it is now. The picture loses more detail, most visibly in busy scenes."
                  onClick={() => handleShrinkRecording("strong")}
                >
                  About half the size
                </button>
                <button type="button" className="btn" onClick={() => setConfirmShrink(false)}>
                  Cancel
                </button>
              </div>
            ) : (
              <button
                type="button"
                className="btn"
                disabled={!!busyLabel}
                title={SHRINK_HELP}
                onClick={() => {
                  setConfirmOverwrite(false);
                  setConfirmShrink(true);
                }}
              >
                <Minimize2 size={13} /> Shrink Recording
              </button>
            )}
          </div>
        </div>

        {/* Final Cut Pro-Style Filmstrip Timeline + Chunky Bracket Handles + Audio Lanes */}
        <div className="timeline-dock">
          {(bladeMarksMs.length > 0 || cutRanges.length > 0) && (
            <div className="blade-bar">
              <span className="mono" style={{ fontSize: 11, color: "var(--text-secondary)" }}>
                {cutRanges.length === 0
                  ? `${interactiveSegments.length} parts · Click any part below to remove it, or press B again to add another split`
                  : `${interactiveSegments.length} kept part(s) · ${cutRanges.length} removed — non-red parts stitch together on save`}
              </span>
              <div style={{ display: "flex", alignItems: "center", gap: 6, flexWrap: "wrap" }}>
                {selectedSegIdx !== null && interactiveSegments[selectedSegIdx] && interactiveSegments.length > 1 && (
                  <button
                    type="button"
                    className="btn btn-danger"
                    style={{ padding: "3px 8px", fontSize: 11 }}
                    onClick={() => handleSnipSegment(selectedSegIdx)}
                  >
                    <Trash2 size={11} /> Remove{" "}
                    {formatTimecode(interactiveSegments[selectedSegIdx].start)}–
                    {formatTimecode(interactiveSegments[selectedSegIdx].end)} (Del)
                  </button>
                )}
                {cutRanges.map((c, idx) => (
                  <button
                    key={`${c.start_ms}-${c.end_ms}-${idx}`}
                    type="button"
                    className="pill pill-warn"
                    style={{ cursor: "pointer" }}
                    title="Restore this removed section"
                    onClick={() => {
                      pushUndoSnapshot();
                      setCutRanges((prev) => prev.filter((_, i) => i !== idx));
                    }}
                  >
                    <span>
                      Restore {formatTimecode(c.start_ms)}–{formatTimecode(c.end_ms)}
                    </span>
                    <X size={11} />
                  </button>
                ))}
                {cutRanges.length > 0 && (
                  <button
                    type="button"
                    className={`btn ${cutFade ? "btn-active-cyan" : ""}`}
                    style={{ padding: "3px 8px", fontSize: 11 }}
                    aria-pressed={cutFade}
                    title="Add a smooth 0.25s dip-to-black and audio fade between stitched parts"
                    onClick={(e) => {
                      e.currentTarget.blur();
                      setCutFade((f) => !f);
                    }}
                  >
                    <Sparkles size={11} /> Fade Cuts
                  </button>
                )}
                {(bladeMarksMs.length > 0 || cutRanges.length > 0) && (
                  <button
                    type="button"
                    className="btn"
                    style={{ padding: "3px 8px", fontSize: 11 }}
                    onClick={() => {
                      pushUndoSnapshot();
                      setBladeMarksMs([]);
                      setCutRanges([]);
                      setCutFade(false);
                      setSelectedSegIdx(null);
                    }}
                  >
                    Clear Cuts
                  </button>
                )}
              </div>
            </div>
          )}

          <div
            ref={timelineRef}
            className="timeline-track-area fcp-timeline"
            onPointerDown={handleTimelinePointerDown}
            onPointerMove={handleTimelinePointerMove}
            onPointerLeave={handleTimelinePointerLeave}
          >
            {/* 12-Frame Video Filmstrip */}
            <div className="filmstrip-row" aria-hidden="true">
              {filmstripUrls.length > 0
                ? filmstripUrls.map((url, idx) => (
                    <img
                      key={idx}
                      src={url}
                      alt=""
                      className="filmstrip-frame"
                      draggable={false}
                    />
                  ))
                : Array.from({ length: 12 }).map((_, idx) => (
                    <div key={idx} className="filmstrip-placeholder" />
                  ))}
            </div>

            {/* Dual Peak + Average Luminance Nit Graph for HDR clips */}
            {clip.is_hdr && nitGraph && (
              <svg
                viewBox="0 0 100 100"
                preserveAspectRatio="none"
                style={{
                  position: "absolute",
                  inset: 0,
                  width: "100%",
                  height: "100%",
                  pointerEvents: "none",
                  opacity: 0.78,
                  zIndex: 2,
                }}
              >
                <line
                  x1="0"
                  y1={nitGraph.y203}
                  x2="100"
                  y2={nitGraph.y203}
                  stroke="rgba(148, 163, 184, 0.25)"
                  strokeWidth="0.4"
                  strokeDasharray="1.5 1.5"
                />
                <line
                  x1="0"
                  y1={nitGraph.y1000}
                  x2="100"
                  y2={nitGraph.y1000}
                  stroke="rgba(245, 158, 11, 0.28)"
                  strokeWidth="0.4"
                  strokeDasharray="1.5 1.5"
                />
                <path d={nitGraph.peakArea} fill="rgba(245, 158, 11, 0.14)" />
                <path d={nitGraph.peakLine} fill="none" stroke="#f59e0b" strokeWidth="0.8" />
                <path d={nitGraph.avgLine} fill="none" stroke="#38bdf8" strokeWidth="0.7" />
              </svg>
            )}

            {/* Dimmed & Hatched Cut-Out Outer Regions */}
            <div
              className="trim-cutout-mask left"
              style={{
                width: `${(startMs / Math.max(1, clip.duration_ms)) * 100}%`,
              }}
            />
            <div
              className="trim-cutout-mask right"
              style={{
                left: `${(endMs / Math.max(1, clip.duration_ms)) * 100}%`,
                right: 0,
              }}
            />

            {/* Snipped Middle Cut Zones */}
            {cutRanges.map((c, idx) => (
              <div
                key={`cut-${idx}`}
                className="cut-zone-mask"
                style={{
                  left: `${(c.start_ms / Math.max(1, clip.duration_ms)) * 100}%`,
                  width: `${((c.end_ms - c.start_ms) / Math.max(1, clip.duration_ms)) * 100}%`,
                }}
              />
            ))}

            {/* Selected Sub-Segment Highlight */}
            {selectedSegIdx !== null && interactiveSegments[selectedSegIdx] && (
              <div
                className="selected-seg-overlay"
                style={{
                  left: `${(interactiveSegments[selectedSegIdx].start / Math.max(1, clip.duration_ms)) * 100}%`,
                  width: `${((interactiveSegments[selectedSegIdx].end - interactiveSegments[selectedSegIdx].start) / Math.max(1, clip.duration_ms)) * 100}%`,
                }}
              />
            )}

            {/* Blade Split Lines */}
            {bladeMarksMs.map((ms) => (
              <div
                key={`blade-${ms}`}
                className="blade-mark-line"
                style={{ left: `${(ms / Math.max(1, clip.duration_ms)) * 100}%` }}
              />
            ))}

            {/* Bold Kept-Range Selection Box + Draggable Kept Duration Pill */}
            <div
              className="trim-selection-box"
              style={{
                left: `${(startMs / Math.max(1, clip.duration_ms)) * 100}%`,
                width: `${((endMs - startMs) / Math.max(1, clip.duration_ms)) * 100}%`,
              }}
            >
              <button
                type="button"
                className="kept-duration-pill mono"
                title="Drag left/right to slide the kept selection window"
                onPointerDown={startSlipDrag}
                onPointerMove={moveSlipDrag}
                onPointerUp={endSlipDrag}
                onPointerCancel={endSlipDrag}
              >
                Kept: {formatTimecode(effectiveKeptMs)}
                {speed !== 1 ? ` (${speed}×)` : ""}
              </button>
            </div>

            {/* Chunky Grabbable Left Bracket Handle ([ ⋮) */}
            <button
              type="button"
              role="slider"
              aria-label="Trim Start handle"
              aria-valuemin={0}
              aria-valuemax={Math.max(0, Math.round(endMs - 250))}
              aria-valuenow={Math.round(startMs)}
              className="fcp-bracket-handle left"
              style={{ left: `${(startMs / Math.max(1, clip.duration_ms)) * 100}%` }}
              onPointerDown={(e) => startDragHandle("in", e)}
              onPointerMove={(e) => moveDragHandle("in", e)}
              onPointerUp={endDragHandle}
              onPointerCancel={endDragHandle}
              onKeyDown={(e) => {
                if (e.key === "ArrowLeft") {
                  e.preventDefault();
                  if (!e.repeat) pushUndoSnapshot();
                  setStartMs((s) => Math.max(0, s - 100));
                } else if (e.key === "ArrowRight") {
                  e.preventDefault();
                  if (!e.repeat) pushUndoSnapshot();
                  setStartMs((s) => Math.min(endMs - 250, s + 100));
                }
              }}
            >
              <span className="bracket-timecode mono">{formatTimecode(startMs)}</span>
              <span className="bracket-grip">[ ⋮</span>
            </button>

            {/* Chunky Grabbable Right Bracket Handle (⋮ ]) */}
            <button
              type="button"
              role="slider"
              aria-label="Trim End handle"
              aria-valuemin={Math.min(clip.duration_ms, Math.round(startMs + 250))}
              aria-valuemax={clip.duration_ms}
              aria-valuenow={Math.round(endMs)}
              className="fcp-bracket-handle right"
              style={{ left: `${(endMs / Math.max(1, clip.duration_ms)) * 100}%` }}
              onPointerDown={(e) => startDragHandle("out", e)}
              onPointerMove={(e) => moveDragHandle("out", e)}
              onPointerUp={endDragHandle}
              onPointerCancel={endDragHandle}
              onKeyDown={(e) => {
                if (e.key === "ArrowLeft") {
                  e.preventDefault();
                  if (!e.repeat) pushUndoSnapshot();
                  setEndMs((v) => Math.max(startMs + 250, v - 100));
                } else if (e.key === "ArrowRight") {
                  e.preventDefault();
                  if (!e.repeat) pushUndoSnapshot();
                  setEndMs((v) => Math.min(clip.duration_ms, v + 100));
                }
              }}
            >
              <span className="bracket-timecode mono">{formatTimecode(endMs)}</span>
              <span className="bracket-grip">⋮ ]</span>
            </button>

            {/* Hover Skimmer Line & Timecode */}
            {skimMs !== null && (
              <div
                className="skim-line"
                style={{ left: `${(skimMs / Math.max(1, clip.duration_ms)) * 100}%` }}
              >
                <span className="skim-timecode mono">{formatTimecode(skimMs)}</span>
              </div>
            )}

            {clip.is_hdr && hoverNit && (
              <div className="nit-tooltip mono">
                {hoverNit.sec}s · Peak {hoverNit.peak} nits · Avg {hoverNit.avg} nits
              </div>
            )}

            {/* Highlight Marker Pins */}
            {clip.markers.map((m) => (
              <button
                key={m.id}
                type="button"
                className="marker-pin-btn"
                title={m.label ?? (m.kind === "manual_pin" ? "Highlight Pin" : "Audio Spike")}
                aria-label={`Jump to marker ${formatTimecode(m.timestamp_ms)}`}
                style={{
                  left: `${(m.timestamp_ms / Math.max(1, clip.duration_ms)) * 100}%`,
                }}
                onPointerDown={(e) => e.stopPropagation()}
                onClick={(e) => {
                  e.stopPropagation();
                  seekTo(m.timestamp_ms);
                }}
              >
                <span
                  className="marker-pin-dot"
                  style={{
                    background:
                      m.kind === "manual_pin" ? "var(--accent-cyan)" : "var(--accent-amber)",
                  }}
                />
              </button>
            ))}

            {/* Playhead */}
            <div
              className="playhead-line"
              style={{ left: `${(currentMs / Math.max(1, clip.duration_ms)) * 100}%` }}
            />
          </div>

          {/* 4 Color-Coded Multi-Track Audio Waveform Lanes (Non-blocking hydration) */}
          <div className="audio-lanes">
            {audioReady && audioTracks.length === 0 && (
              <div style={{ fontSize: 11.5, color: "var(--text-muted)", padding: "6px 2px" }}>
                This clip has no audio.
              </div>
            )}
            {audioTracks.map((track, i) => {
              const lane = lanes[i];
              const color = LANE_COLORS[i % LANE_COLORS.length];
              return (
                <div key={track.track_index} className="audio-lane">
                  <div className="lane-controls">
                    <span className="lane-badge" style={{ background: color }} />
                    <span
                      style={{
                        width: 68,
                        fontSize: 11.5,
                        fontWeight: 600,
                        overflow: "hidden",
                        textOverflow: "ellipsis",
                        whiteSpace: "nowrap",
                      }}
                    >
                      {track.name}
                    </span>
                    <button
                      type="button"
                      className={`mini-toggle ${lane?.muted ? "muted" : ""}`}
                      title={`Mute (${i + 1})`}
                      aria-label={`Mute ${track.name}`}
                      onClick={() =>
                        setLanes((prev) =>
                          prev.map((l, idx) => (idx === i ? { ...l, muted: !l.muted } : l))
                        )
                      }
                    >
                      M
                    </button>
                    <button
                      type="button"
                      className={`mini-toggle ${lane?.solo ? "solo" : ""}`}
                      title="Solo"
                      aria-label={`Solo ${track.name}`}
                      onClick={() =>
                        setLanes((prev) =>
                          prev.map((l, idx) => (idx === i ? { ...l, solo: !l.solo } : l))
                        )
                      }
                    >
                      S
                    </button>
                    <button
                      type="button"
                      className={`mini-toggle ${lane?.noise_reduction ? "nr-on" : ""}`}
                      title="Speech Noise Reduction on Export (Highpass + FFT)"
                      aria-label={`Noise reduction ${track.name}`}
                      onClick={() =>
                        setLanes((prev) =>
                          prev.map((l, idx) =>
                            idx === i ? { ...l, noise_reduction: !l.noise_reduction } : l
                          )
                        )
                      }
                    >
                      NR
                    </button>
                    <input
                      type="range"
                      aria-label={`${track.name} volume`}
                      min={0}
                      max={2}
                      step={0.05}
                      style={{ width: 58 }}
                      value={lane?.gain ?? 1}
                      onChange={(e) => {
                        const val = Number(e.target.value);
                        setLanes((prev) =>
                          prev.map((l, idx) => (idx === i ? { ...l, gain: val } : l))
                        );
                      }}
                    />
                  </div>

                  {track.peaks.length > 0 ? (
                    <div
                      className="waveform-bars"
                      style={{ opacity: lane?.muted ? 0.2 : 1 }}
                    >
                      {track.peaks.map((pk, idx) => (
                        <div
                          key={idx}
                          className="waveform-bar"
                          style={{
                            height: `${Math.max(8, Math.round(pk * 100))}%`,
                            background: color,
                          }}
                        />
                      ))}
                    </div>
                  ) : (
                    <div className="waveform-loading mono">
                      {hydratingAudio ? "Analyzing audio waveform..." : "No waveform data"}
                    </div>
                  )}
                </div>
              );
            })}
          </div>
        </div>
      </div>

      {/* Right Export, HDR Lab & Share Inspector */}
      <aside className="inspector">
        <div className="tab-strip" role="tablist">
          <button
            type="button"
            role="tab"
            aria-selected={tab === "discord"}
            className={`tab-btn ${tab === "discord" ? "active" : ""}`}
            onClick={() => setTab("discord")}
          >
            Discord
          </button>
          <button
            type="button"
            role="tab"
            aria-selected={tab === "local"}
            className={`tab-btn ${tab === "local" ? "active" : ""}`}
            onClick={() => setTab("local")}
          >
            Export
          </button>
          <button
            type="button"
            role="tab"
            aria-selected={tab === "youtube"}
            className={`tab-btn ${tab === "youtube" ? "active" : ""}`}
            onClick={() => setTab("youtube")}
          >
            YouTube
          </button>
        </div>

        {/* HDR -> SDR Tone-Map Lab Card */}
        {clip.is_hdr && (
          <div className="panel-card">
            <div className="field-row">
              <span className="field-label-with-tip">
                <span className="panel-label" style={{ display: "flex", alignItems: "center", gap: 5 }}>
                  <Sparkles size={12} color="var(--accent-amber)" /> HDR → SDR Tone-Map Lab
                </span>
                <HelpTip
                  text="Fine-tunes how bright HDR highlights compress down for Discord or SDR monitors without washing out colors."
                  recommendation="BT.2390 at 203 nits."
                />
              </span>
              <button
                type="button"
                className="btn"
                style={{ padding: "2px 6px", fontSize: 10.5 }}
                onClick={() => setTonemap({ ...DEFAULT_TONEMAP })}
              >
                <RotateCcw size={11} /> Reset
              </button>
            </div>
            <div className="mono" style={{ fontSize: 10.5, color: "var(--accent-amber)" }}>
              MaxCLL {clip.hdr_stats.max_cll} nits · MaxFALL {clip.hdr_stats.max_fall} nits
            </div>
            <div style={{ fontSize: 10.5, color: "var(--text-secondary)" }}>
              Preview is approximate — the export is tone-mapped by FFmpeg.
            </div>

            <div className="field-row">
              <span className="field-label-with-tip">
                Algorithm
                <HelpTip
                  text="BT.2390 preserves true game colors; Filmic adds contrast punch; Mobius protects bright sky/muzzle highlights. The split-screen preview is a quick approximation: the exported file is tone-mapped by FFmpeg and can look somewhat different, so check a short export before a long one."
                  recommendation="BT.2390."
                />
              </span>
              <select
                value={tonemap.algorithm}
                onChange={(e) =>
                  setTonemap({ ...tonemap, algorithm: e.target.value as ToneMapAlgorithm })
                }
              >
                <option value="bt2390">BT.2390 (Broadcast)</option>
                <option value="aces">Filmic (Punchy)</option>
                <option value="mobius">Mobius (Highlights)</option>
              </select>
            </div>

            <label className="field-row">
              <span>Target Peak ({Math.round(tonemap.target_peak_nits)} nits)</span>
              <input
                type="range"
                min={100}
                max={400}
                step={5}
                value={tonemap.target_peak_nits}
                onChange={(e) =>
                  setTonemap({ ...tonemap, target_peak_nits: Number(e.target.value) })
                }
              />
            </label>

            <label className="field-row">
              <span>Exposure ({tonemap.exposure.toFixed(2)})</span>
              <input
                type="range"
                min={0.6}
                max={1.6}
                step={0.02}
                value={tonemap.exposure}
                onChange={(e) => setTonemap({ ...tonemap, exposure: Number(e.target.value) })}
              />
            </label>

            <label className="field-row">
              <span>Saturation ({tonemap.saturation.toFixed(2)})</span>
              <input
                type="range"
                min={0.6}
                max={1.5}
                step={0.02}
                value={tonemap.saturation}
                onChange={(e) => setTonemap({ ...tonemap, saturation: Number(e.target.value) })}
              />
            </label>

            <label className="field-row">
              <span>Contrast ({tonemap.contrast.toFixed(2)})</span>
              <input
                type="range"
                min={0.75}
                max={1.4}
                step={0.02}
                value={tonemap.contrast}
                onChange={(e) => setTonemap({ ...tonemap, contrast: Number(e.target.value) })}
              />
            </label>

            {!videoSrc.includes("/proxy/") && (
              <button
                type="button"
                className="btn"
                style={{ fontSize: 11 }}
                disabled={generatingProxy}
                onClick={handleGenerateProxy}
              >
                {generatingProxy ? "Building NVDEC Proxy..." : "Build Tone-Mapped Preview Proxy"}
              </button>
            )}
          </div>
        )}

        {/* Tab-Specific Actions */}
        {tab === "discord" && (
          <div className="panel-card">
            <div className="field-row">
              <span className="field-label-with-tip">
                <span className="panel-label">Discord Smart Size-Fitter</span>
                <HelpTip
                  text="Chooses the resolution (never below 720p), the frame rate and the bitrate so your clip fits under the size limit. The file is measured afterwards and encoded again if it came out too large."
                  recommendation="10 MB for free Discord; 50 MB for Nitro Basic; 100 MB for a fully boosted server."
                />
              </span>
            </div>
            <div className="size-pills">
              {SIZE_CHOICES_MB.map((mb) => (
                <button
                  type="button"
                  key={mb}
                  className={`size-pill ${discordLimitMb === mb ? "active" : ""}`}
                  onClick={() => {
                    setDiscordLimitMb(mb);
                    setCustomSizeText("");
                  }}
                >
                  {mb} MB
                </button>
              ))}
            </div>
            <label className="field-row">
              <span className="field-label-with-tip">
                Other size (MB)
                <HelpTip
                  text={`Any whole number from ${CUSTOM_SIZE_MIN_MB} to ${CUSTOM_SIZE_MAX_MB}, for a limit the buttons do not cover.`}
                />
              </span>
              <input
                type="number"
                className="mono"
                style={{ width: 76 }}
                min={CUSTOM_SIZE_MIN_MB}
                max={CUSTOM_SIZE_MAX_MB}
                step={1}
                placeholder="—"
                aria-label="Other size in MB"
                value={customSizeText}
                onChange={(e) => {
                  setCustomSizeText(e.target.value);
                  const mb = parseCustomSizeMb(e.target.value);
                  if (mb !== null) setDiscordLimitMb(mb);
                }}
                onBlur={() => {
                  // Something that is not a usable size: show the size that is in effect.
                  if (parseCustomSizeMb(customSizeText) === null) {
                    setCustomSizeText(
                      SIZE_CHOICES_MB.includes(discordLimitMb) ? "" : String(discordLimitMb)
                    );
                  }
                }}
              />
            </label>

            {discordPlan && (
              <div
                className="mono"
                style={{
                  fontSize: 11,
                  color: discordOverWarning ? "#fbbf24" : "var(--text-secondary)",
                  background: "var(--bg-panel)",
                  padding: "6px 8px",
                  borderRadius: 5,
                  border: "1px solid var(--border-hairline)",
                }}
              >
                Plan: {discordPlan.out_width}x{discordPlan.out_height}@{discordPlan.out_fps} ·{" "}
                {discordPlan.video_bitrate_kbps} kbps · Est.{" "}
                {formatBytes(discordPlan.estimated_size_bytes)}
              </div>
            )}
            {discordPlan?.below_sharpness_floor && !discordTooLong && (
              <div style={{ fontSize: 11, color: "#fbbf24" }}>
                At this length, {discordLimitMb} MB is not enough for a sharp 720p picture: it
                will look soft or blocky in motion. A shorter selection or a larger size looks
                better.
              </div>
            )}
            {discordTooLong && (
              <div style={{ fontSize: 11, color: "#fbbf24" }}>
                This selection is too long to fit in {discordLimitMb} MB at a watchable quality
                {discordPlan?.max_fit_duration_secs
                  ? ` (about ${formatFitDuration(discordPlan.max_fit_duration_secs)} would fit)`
                  : ""}
                . Shorten the selection or pick a larger size.
              </div>
            )}

            <label className="field-row">
              <span className="field-label-with-tip">
                Use AV1 (Higher Sharpness)
                <HelpTip
                  text="AV1 squeezes sharper video into 10 MB, though some mobile Discord clients prefer H.264 (unchecked)."
                  recommendation="Unchecked for mobile compatibility; checked for desktop."
                />
              </span>
              <input
                type="checkbox"
                checked={discordAv1 && av1Supported}
                disabled={!av1Supported}
                title={av1Supported ? undefined : "This GPU cannot encode AV1; H.264 is used."}
                onChange={(e) => setDiscordAv1(e.target.checked)}
              />
            </label>
            <label className="field-row">
              <span className="field-label-with-tip">
                Normalize Audio Loudness
                <HelpTip text={LOUDNESS_TIP} recommendation={LOUDNESS_TIP_RECOMMENDATION} />
              </span>
              <input
                type="checkbox"
                checked={normalizeLoudness}
                onChange={(e) => setNormalizeLoudness(e.target.checked)}
              />
            </label>

            <button
              type="button"
              className="btn btn-primary"
              disabled={!!busyLabel || discordTooLong}
              onClick={() => handleDiscordExport(false)}
            >
              <ClipboardCopy size={14} /> Fit {discordLimitMb} MB & Copy (Ctrl+V)
            </button>

            <div className="discord-export-note">
              <span>
                Also saves an MP4 in <code className="mono">LumaClip\Exports</code>
              </span>
              <button
                type="button"
                className="link-btn-inline"
                title="Open LumaClip\Exports folder in Explorer"
                onClick={() =>
                  invoke("open_exports_folder").catch((e) => setErrorMsg(String(e)))
                }
              >
                <FolderOpen size={11} /> Open Exports
              </button>
            </div>

            {clipboardFailed && lastExportForClipboard && (
              <button type="button" className="btn btn-amber" onClick={handleRetryClipboardCopy}>
                <ClipboardCopy size={14} /> Retry Clipboard Copy
              </button>
            )}

            {config.upload.discord_webhooks.length > 0 ? (
              <>
                <div className="field-row" style={{ marginTop: 4 }}>
                  <span>Webhook</span>
                  <select
                    value={selectedWebhookId}
                    onChange={(e) => setSelectedWebhookId(e.target.value)}
                  >
                    {config.upload.discord_webhooks.map((w) => (
                      <option key={w.id} value={w.id}>
                        {w.name}
                      </option>
                    ))}
                  </select>
                </div>
                <button
                  type="button"
                  className="btn"
                  disabled={!!busyLabel || !selectedWebhookId || discordTooLong}
                  onClick={() => handleDiscordExport(true)}
                >
                  <Send size={13} /> Post Directly to Discord
                </button>
              </>
            ) : (
              <button
                type="button"
                className="btn"
                style={{ fontSize: 11.5 }}
                onClick={() => onOpenSettings("sharing")}
              >
                <Settings size={12} /> Configure Discord Webhook in Settings
              </button>
            )}
          </div>
        )}

        {tab === "local" && (
          <div className="panel-card">
            <div className="panel-label">Export to Exports Subfolder</div>
            <div className="field-row" style={{ alignItems: "flex-start" }}>
              <span className="field-label-with-tip">
                Set up for
                <HelpTip
                  text="Sets the choices below (and the crop, for upright video) to suit the place you are posting to. A picture is never enlarged, so a small recording stays below the sizes named. You can still change any choice afterwards. What you pick yourself in a box below is remembered for next time; what a preset sets is not."
                  recommendation="Leave alone for a file you keep or share directly."
                />
              </span>
              <div style={{ display: "flex", gap: 6, flexWrap: "wrap", justifyContent: "flex-end" }}>
                {exportPresets.map((preset) => (
                  <button
                    key={preset.id}
                    type="button"
                    className={`size-pill ${activePreset?.id === preset.id ? "active" : ""}`}
                    style={{ padding: "6px 10px" }}
                    aria-pressed={activePreset?.id === preset.id}
                    onClick={() => applyPreset(preset)}
                  >
                    {preset.label}
                  </button>
                ))}
              </div>
            </div>
            {activePreset && (
              <div style={{ fontSize: 11, color: "var(--text-muted)" }}>{activePreset.summary}</div>
            )}
            {activePreset && presetOverLength && (
              <div style={{ fontSize: 11, color: "#fbbf24" }}>
                This selection is {formatFitDuration(effectiveKeptMs / 1000)} long.{" "}
                {activePreset.limitNote}
              </div>
            )}
            {clip.is_hdr && (
              <label className="field-row">
                <span className="field-label-with-tip">
                  Preserve Native 10-bit HDR
                  <HelpTip
                    text="Keeps full HDR luminance for HDR TVs/monitors and YouTube. Turn OFF to convert to standard SDR MP4."
                    recommendation="ON for YouTube/HDR playback; OFF for sharing."
                  />
                </span>
                <input
                  type="checkbox"
                  checked={keepHdr}
                  onChange={(e) => setKeepHdr(e.target.checked)}
                />
              </label>
            )}
            {keepHdr && clip.is_hdr ? (
              <div style={{ fontSize: 11, color: "var(--text-muted)" }}>
                The HDR export keeps the recording's own picture. Quality, format, resolution
                and frame-rate choices are for SDR exports: turn the switch above off to use
                them.
              </div>
            ) : (
              <>
                <div className="field-row">
                  <span className="field-label-with-tip">
                    Quality
                    <HelpTip
                      text="How strongly the export is compressed. In the busy moments of a clip, Best may use as much data per second as the recording's busiest second holds, converted for the chosen format; Balanced three quarters of that; Smaller file half. Calm moments are compressed a little less or more to match. H.264 needs more data than HEVC or AV1 for the same picture, so an H.264 export of an AV1 recording can be larger than the recording."
                      recommendation="Balanced."
                    />
                  </span>
                  <select
                    aria-label="Export quality"
                    value={exportQuality}
                    onChange={(e) => chooseByHand({ quality: e.target.value as ExportQuality })}
                  >
                    <option value="smaller">Smaller file</option>
                    <option value="balanced">Balanced</option>
                    <option value="best">Best</option>
                  </select>
                </div>
                <div className="field-row">
                  <span className="field-label-with-tip">
                    Format
                    <HelpTip
                      text="H.264 plays everywhere. HEVC and AV1 give a smaller file at the same quality, but some phones, older TVs, browsers and editors cannot play them."
                      recommendation="H.264 for sharing."
                    />
                  </span>
                  <select
                    aria-label="Export format"
                    value={exportCodec === "av1" && !av1Supported ? "auto" : exportCodec}
                    onChange={(e) => chooseByHand({ codec: e.target.value as ExportCodec })}
                  >
                    <option value="auto">H.264</option>
                    <option value="hevc">HEVC</option>
                    <option value="av1" disabled={!av1Supported}>
                      {av1Supported ? "AV1" : "AV1 (not on this GPU)"}
                    </option>
                  </select>
                </div>
                {exportTooBigForH264 && (exportCodec === "auto" || exportCodec === "h264") && (
                  <div style={{ fontSize: 11, color: "#fbbf24" }}>
                    This picture is {exportSize.width}x{exportSize.height}. H.264 stops at{" "}
                    {H264_MAX_DIMENSION} pixels a side, so the export will be{" "}
                    {av1Supported ? "AV1" : "HEVC"} instead. Pick a lower resolution to get
                    H.264.
                  </div>
                )}
                {exportResolutions.length > 0 && (
                  <div className="field-row">
                    <span className="field-label-with-tip">
                      Resolution
                      <HelpTip
                        text="Scales the picture down. A smaller picture gives a much smaller file."
                        recommendation="Original, unless the file has to be small."
                      />
                    </span>
                    <select
                      aria-label="Export resolution"
                      value={exportHeightLimit ?? ""}
                      onChange={(e) =>
                        chooseByHand({
                          max_height: e.target.value === "" ? null : Number(e.target.value),
                        })
                      }
                    >
                      <option value="">
                        Original (
                        {exportUpright
                          ? `${exportSrcWidth} x ${exportSrcHeight}`
                          : `${exportSrcHeight}p`}
                        )
                      </option>
                      {exportResolutions.map((r) => (
                        <option key={r.maxHeight} value={r.maxHeight}>
                          {r.label}
                        </option>
                      ))}
                    </select>
                  </div>
                )}
                {exportFpsChoices.length > 0 && (
                  <div className="field-row">
                    <span className="field-label-with-tip">
                      Frame rate
                      <HelpTip
                        text="Lowers the frame rate. Where it can, the export shows every second or third frame so motion stays even: a 144 fps clip becomes 48 fps under the 60 limit."
                        recommendation="Original, unless the file has to be small."
                      />
                    </span>
                    <select
                      aria-label="Export frame rate"
                      value={exportFpsLimit ?? ""}
                      onChange={(e) =>
                        chooseByHand({
                          max_fps: e.target.value === "" ? null : Number(e.target.value),
                        })
                      }
                    >
                      <option value="">Original ({clip.fps} fps)</option>
                      {exportFpsChoices.map((f) => (
                        <option key={f} value={f}>
                          Up to {f} fps
                        </option>
                      ))}
                    </select>
                  </div>
                )}
              </>
            )}
            <label className="field-row">
              <span className="field-label-with-tip">
                Normalize Audio Loudness
                <HelpTip text={LOUDNESS_TIP} recommendation={LOUDNESS_TIP_RECOMMENDATION} />
              </span>
              <input
                type="checkbox"
                checked={normalizeLoudness}
                onChange={(e) => setNormalizeLoudness(e.target.checked)}
              />
            </label>
            <label className="field-row">
              <span>Delete Raw Replay After Export</span>
              <input
                type="checkbox"
                checked={deleteOriginal}
                onChange={(e) => setDeleteOriginal(e.target.checked)}
              />
            </label>
            <button
              type="button"
              className="btn btn-primary"
              disabled={!!busyLabel}
              onClick={handleLocalExport}
            >
              <Download size={14} />
              {keepHdr && clip.is_hdr ? "Export Native 10-bit HDR" : "Export MP4"}
            </button>
          </div>
        )}

        {tab === "youtube" && (
          <div className="panel-card">
            <div className="field-row">
              <span className="panel-label">
                {clip.is_hdr ? "YouTube (Native HDR)" : "YouTube Export"}
              </span>
              <span className="pill pill-live">NO SIGN-IN</span>
            </div>

            <div style={{ fontSize: 11.5, color: "#94a3b8", lineHeight: 1.45 }}>
              {clip.is_hdr
                ? "Exports a native 10-bit HDR MP4 to LumaClip\\Exports, copies the file to your clipboard, and opens YouTube Studio — zero Google Cloud setup or upload caps."
                : "Exports a full-quality MP4 to LumaClip\\Exports, copies the file to your clipboard, and opens YouTube Studio — zero Google Cloud setup or upload caps."}
            </div>

            <label className="field-row">
              <span className="field-label-with-tip">
                Normalize Audio Loudness
                <HelpTip text={LOUDNESS_TIP} recommendation={LOUDNESS_TIP_RECOMMENDATION} />
              </span>
              <input
                type="checkbox"
                checked={normalizeLoudness}
                onChange={(e) => setNormalizeLoudness(e.target.checked)}
              />
            </label>

            <button
              type="button"
              className="btn btn-primary"
              disabled={!!busyLabel}
              onClick={handleExportForYouTube}
            >
              <Upload size={14} />{" "}
              {clip.is_hdr
                ? "Export Native HDR & Open YouTube Studio"
                : "Export MP4 & Open YouTube Studio"}
            </button>

            <div style={{ display: "flex", gap: 6, flexWrap: "wrap" }}>
              <button
                type="button"
                className="btn"
                style={{ flex: 1, fontSize: 11.5 }}
                onClick={() =>
                  invoke("open_youtube_studio").catch((e) => setErrorMsg(String(e)))
                }
              >
                <ExternalLink size={12} /> Open YouTube Studio
              </button>
              {lastYouTubeExportPath ? (
                <button
                  type="button"
                  className="btn"
                  style={{ flex: 1, fontSize: 11.5 }}
                  onClick={() =>
                    invoke("reveal_exported_file", { path: lastYouTubeExportPath }).catch((e) =>
                      setErrorMsg(String(e))
                    )
                  }
                >
                  <FolderOpen size={12} /> Reveal Exported File
                </button>
              ) : (
                <button
                  type="button"
                  className="btn"
                  style={{ flex: 1, fontSize: 11.5 }}
                  onClick={() =>
                    invoke("open_exports_folder").catch((e) => setErrorMsg(String(e)))
                  }
                >
                  <FolderOpen size={12} /> Open Exports
                </button>
              )}
            </div>
          </div>
        )}

        {/* Shared Links History Card */}
        {clip.uploads.length > 0 && (
          <div className="panel-card">
            <div className="panel-label">Shared Links</div>
            {clip.uploads.map((u) => (
              <div key={u.id} className="field-row" style={{ fontSize: 11.5 }}>
                <span className="pill pill-sdr">{u.provider}</span>
                <span className="selectable telemetry-truncate mono" style={{ flex: 1 }}>
                  {u.url}
                </span>
                <button
                  type="button"
                  className="btn btn-icon"
                  style={{ minWidth: 24, minHeight: 24, padding: 3 }}
                  title="Copy link"
                  aria-label="Copy shared link"
                  onClick={() => navigator.clipboard.writeText(u.url).catch(() => {})}
                >
                  <ExternalLink size={11} />
                </button>
              </div>
            ))}
          </div>
        )}

        {/* Progress & Status */}
        {busyLabel && (
          <div className="panel-card">
            <div className="field-row">
              <span style={{ fontSize: 11.5 }}>{busyLabel}</span>
              <span className="mono">{Math.round(progress * 100)}%</span>
            </div>
            <div className="progress-track">
              <div className="progress-bar" style={{ width: `${Math.round(progress * 100)}%` }} />
            </div>
            <button
              type="button"
              className="btn btn-danger"
              style={{ padding: "4px 8px", fontSize: 11.5 }}
              onClick={handleCancelActiveJob}
            >
              <Square size={11} /> Cancel Job
            </button>
          </div>
        )}

        {statusMsg && (
          <div
            className="panel-card status-text"
            style={{ borderColor: "rgba(52, 211, 153, 0.4)", color: "var(--accent-emerald)" }}
          >
            <div style={{ display: "flex", gap: 6, alignItems: "flex-start", fontSize: 11.5 }}>
              <Check size={14} style={{ flexShrink: 0, marginTop: 1 }} />
              <span style={{ wordBreak: "break-word" }}>{statusMsg}</span>
            </div>
          </div>
        )}

        {exportNotice && !busyLabel && (
          <div
            className="panel-card"
            role="status"
            style={{ borderColor: "rgba(251, 191, 36, 0.45)", color: "var(--accent-amber)", fontSize: 11.5 }}
          >
            <span style={{ wordBreak: "break-word" }}>{exportNotice}</span>
          </div>
        )}

        {errorMsg && (
          <div
            className="panel-card error-text"
            style={{ borderColor: "rgba(244, 63, 94, 0.45)", color: "#fb7185", fontSize: 11.5 }}
          >
            <span style={{ wordBreak: "break-word" }}>{errorMsg}</span>
          </div>
        )}
      </aside>
    </div>
  );
}
