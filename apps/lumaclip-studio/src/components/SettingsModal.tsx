import { invoke } from "@tauri-apps/api/core";
import {
  CheckCircle2,
  ChevronRight,
  Download,
  FolderOpen,
  Keyboard,
  Plus,
  Sparkles,
  Trash2,
  X,
} from "lucide-react";
import { useEffect, useRef, useState } from "react";
import {
  estimateRingFootprintBytes,
  formatBytes,
  MAX_REPLAY_DURATION_SECS,
  MAX_CUSTOM_BITRATE_MBPS,
  MIN_CUSTOM_BITRATE_MBPS,
  MIN_REPLAY_DURATION_SECS,
  ENCODER_MODES,
  QUALITY_STEPS,
  REPLAY_DURATION_PRESETS,
  describeEncoderMode,
  describeRecordingBitrate,
  encoderModeLabel,
  encoderModeOf,
  expectedRecordingHeight,
  qualityStepLabel,
  recordingBitrateLimitMbps,
  type AppConfig,
  type AudioDeviceInfo,
  type CaptureMode,
  type DiscordWebhookTarget,
  type EncoderMode,
  type FfmpegStatus,
  type HardwareCapabilities,
  type QualityTier,
  type ResolutionPreset,
  type RingStorageMode,
  type SettingsTab,
  type VideoCodec,
  type ResolvedProgramPath,
  type UnsavedRecordingsInfo,
  type UnsavedRetryInfo,
  SIZE_CHOICES_MB,
  exeEntriesOverlap,
  isUnidentifiedExeEntry,
  mergeAppLists,
  exeEntryFileName,
  isExePathEntry,
  normalizeExeEntry,
  parseExeEntry,
} from "../old-types";
import {
  assignExclusiveHotkey,
  findDuplicateHotkeys,
  formatHotkeyFromEvent,
  type HotkeyField,
} from "../utils/hotkeys";
import { HelpTip } from "./HelpTip";
import { NumberField } from "./NumberField";

interface SettingsModalProps {
  config: AppConfig;
  initialTab?: SettingsTab;
  onClose: () => void;
  onSave: (cfg: AppConfig) => Promise<void>;
  onOpenWizard: () => void;
}

function splitCsv(val: string): string[] {
  return val
    .split(",")
    .map((s) => s.trim())
    .filter(Boolean);
}

function spikeSensitivityValue(db: number): "low" | "medium" | "high" {
  if (db >= -4.5) return "low";
  if (db <= -9.0) return "high";
  return "medium";
}

function sensitivityToDb(level: "low" | "medium" | "high"): number {
  if (level === "low") return -3.0;
  if (level === "high") return -12.0;
  return -6.0;
}

/** One entry of the ignore / "always treat as a game" lists; click removes it. */
function ExeEntryPill({
  entry,
  title,
  onRemove,
}: {
  entry: string;
  title: string;
  onRemove: () => void;
}) {
  const unidentified = isUnidentifiedExeEntry(entry);
  return (
    <button
      type="button"
      className="pill pill-idle"
      style={{
        cursor: "pointer",
        ...(unidentified
          ? { borderColor: "var(--accent-amber)", color: "var(--accent-amber)" }
          : {}),
      }}
      title={title}
      onClick={onRemove}
    >
      <span>
        {exeEntryFileName(entry)}
        {isExePathEntry(entry) ? "" : " (any folder)"}
      </span>
      <X size={11} />
    </button>
  );
}

export function SettingsModal({
  config,
  initialTab,
  onClose,
  onSave,
  onOpenWizard,
}: SettingsModalProps) {
  const dialogRef = useRef<HTMLDialogElement | null>(null);
  const [tab, setTab] = useState<SettingsTab>(initialTab ?? "video");
  const [draft, setDraft] = useState<AppConfig>(() => structuredClone(config));
  const draftRef = useRef(draft);
  draftRef.current = draft;
  const [voiceAppsText, setVoiceAppsText] = useState(() =>
    config.audio.voice_app_executables.join(", ")
  );
  const [blockedExesText, setBlockedExesText] = useState(() =>
    config.privacy.blocked_executables.join(", ")
  );
  const [blockedTitlesText, setBlockedTitlesText] = useState(() =>
    config.privacy.blocked_title_substrings.join(", ")
  );

  const [hardware, setHardware] = useState<HardwareCapabilities | null>(null);
  // The picture height the bitrate limits on the Quality choices are worked out for.
  const recordingHeight = expectedRecordingHeight(draft, hardware);
  const [mics, setMics] = useState<AudioDeviceInfo[]>([]);
  const [ffmpegStatus, setFfmpegStatus] = useState<FfmpegStatus | null>(null);

  const [forcedExeDraft, setForcedExeDraft] = useState("");
  const [forcedExeError, setForcedExeError] = useState<string | null>(null);
  // A path that was added without the host being able to look at the file.
  const [forcedExeNote, setForcedExeNote] = useState<string | null>(null);
  // True while the host resolves a typed path (a sleeping disk or an unreachable share can
  // take seconds). Add and Save wait for it: a Save in between would drop the entry.
  const [resolvingForcedExe, setResolvingForcedExe] = useState(false);
  // The two app lists as they were when Settings opened: what the user's edits are
  // measured against when saving (see mergeListEdits).
  const baseAppLists = useRef({
    ignored: [...(config.video.ignored_game_executables ?? [])],
    forced: [...(config.video.forced_game_executables ?? [])],
  });
  const [unsaved, setUnsaved] = useState<UnsavedRecordingsInfo | null>(null);
  const [retryingUnsaved, setRetryingUnsaved] = useState(false);
  // What the last "Try Again" did; keeps the card up after the last recording was saved.
  const [unsavedNote, setUnsavedNote] = useState<string | null>(null);
  const [whName, setWhName] = useState("");
  const [whUrl, setWhUrl] = useState("");
  const [msg, setMsg] = useState<string | null>(null);
  const [errMsg, setErrMsg] = useState<string | null>(null);
  const [hotkeyNotice, setHotkeyNotice] = useState<string | null>(null);
  const [saving, setSaving] = useState(false);
  const [exportingDiag, setExportingDiag] = useState(false);
  const [capturingKey, setCapturingKey] = useState<null | HotkeyField>(null);

  useEffect(() => {
    const dlg = dialogRef.current;
    if (dlg && !dlg.open) {
      dlg.showModal();
    }
  }, []);

  const refreshUnsaved = () =>
    invoke<UnsavedRecordingsInfo>("get_unsaved_recordings")
      .then(setUnsaved)
      .catch(() => {});

  // The files can be deleted in Explorer while this dialog is open (Open Folder invites
  // it): look again when the window comes back to the front.
  useEffect(() => {
    const onFocus = () => void refreshUnsaved();
    window.addEventListener("focus", onFocus);
    return () => window.removeEventListener("focus", onFocus);
  }, []);

  const retryUnsaved = async () => {
    setRetryingUnsaved(true);
    setUnsavedNote("Saving the recordings again. Long recordings can take a few minutes.");
    try {
      const r = await invoke<UnsavedRetryInfo>("retry_unsaved_recordings");
      const parts: string[] = [];
      if (r.saved > 0) {
        parts.push(`${r.saved} saved to your clips`);
      }
      if (r.discarded > 0) {
        parts.push(
          `${r.discarded} had already been saved before, so only the left-over ${r.discarded === 1 ? "file was" : "files were"} removed`
        );
      }
      if (r.failed > 0) {
        parts.push(
          `${r.failed} still could not be saved${r.last_error ? ` (${r.last_error})` : ""} and ${r.failed === 1 ? "was" : "were"} left where ${r.failed === 1 ? "it is" : "they are"}`
        );
      }
      setUnsavedNote(parts.length > 0 ? `${parts.join("; ")}.` : "There was nothing left to try.");
    } catch (e) {
      setUnsavedNote(`Trying again failed: ${String(e)}`);
    } finally {
      setRetryingUnsaved(false);
      await refreshUnsaved();
    }
  };

  useEffect(() => {
    invoke<HardwareCapabilities>("get_system_hardware")
      .then(setHardware)
      .catch(() => {});
    invoke<AudioDeviceInfo[]>("list_audio_input_devices")
      .then(setMics)
      .catch(() => {});
    void refreshUnsaved();
    invoke<boolean>("get_autostart_enabled")
      .then((enabled) => {
        setDraft((d) => ({ ...d, start_with_windows: enabled }));
      })
      .catch(() => {});
  }, []);

  useEffect(() => {
    invoke<FfmpegStatus>("check_ffmpeg_status", {
      overridePath: draft.ffmpeg_path ?? null,
    })
      .then(setFfmpegStatus)
      .catch(() => {});
  }, [draft.ffmpeg_path]);

  useEffect(() => {
    if (!capturingKey) return;
    // A combination that is currently registered never reaches this window (Windows
    // delivers it to the recorder, which would save a clip instead): release the global
    // hotkeys for the duration of the capture.
    void invoke("set_hotkeys_suspended", { suspended: true }).catch(() => {});
    const onKeyDown = (e: KeyboardEvent) => {
      e.preventDefault();
      e.stopPropagation();
      if (e.key === "Escape") {
        setCapturingKey(null);
        return;
      }
      const parsed = formatHotkeyFromEvent(e);
      if (parsed.hint) {
        setHotkeyNotice(parsed.hint);
        return;
      }
      if (!parsed.combo) return;
      const combo = parsed.combo;
      // Computed outside the state updater: an updater may run later, during render, after
      // the notice below was already set - which dropped the "swapped" message.
      const { nextHotkeys, swappedWithLabel, takenByLabel } = assignExclusiveHotkey(
        draftRef.current.hotkeys,
        capturingKey,
        combo
      );
      setDraft((d) => ({ ...d, hotkeys: nextHotkeys }));
      setHotkeyNotice(
        takenByLabel
          ? `"${combo}" is the ${takenByLabel} hotkey. Pick another combination, or change that hotkey first.`
          : swappedWithLabel
            ? `Swapped "${combo}" with ${swappedWithLabel} so every hotkey stays unique.`
            : null
      );
      setCapturingKey(null);
    };
    // Clicking anywhere (another field, a tab, Reset) leaves capture mode instead of
    // leaving the whole dialog deaf to the keyboard until Escape.
    const onPointerDown = () => setCapturingKey(null);
    window.addEventListener("keydown", onKeyDown, true);
    window.addEventListener("pointerdown", onPointerDown, true);
    return () => {
      window.removeEventListener("keydown", onKeyDown, true);
      window.removeEventListener("pointerdown", onPointerDown, true);
      void invoke("set_hotkeys_suspended", { suspended: false }).catch(() => {});
    };
  }, [capturingKey]);

  const addWebhook = async () => {
    if (!whName.trim() || !whUrl.trim()) return;
    setErrMsg(null);
    setMsg(null);
    try {
      const target = await invoke<DiscordWebhookTarget>("save_discord_webhook", {
        name: whName.trim(),
        webhookUrl: whUrl.trim(),
      });
      setDraft((d) => ({
        ...d,
        upload: {
          ...d.upload,
          discord_webhooks: [...d.upload.discord_webhooks, target],
        },
      }));
      setWhName("");
      setWhUrl("");
      setMsg("Discord webhook saved securely in Windows Credential Manager.");
    } catch (e) {
      setErrMsg(String(e));
    }
  };

  const removeWebhook = async (id: string) => {
    setErrMsg(null);
    try {
      await invoke("delete_discord_webhook", { id });
      setDraft((d) => ({
        ...d,
        upload: {
          ...d.upload,
          discord_webhooks: d.upload.discord_webhooks.filter((w) => w.id !== id),
        },
      }));
    } catch (e) {
      setErrMsg(String(e));
    }
  };

  const handlePickClipsFolder = async () => {
    try {
      const picked = await invoke<string | null>("pick_folder", {
        title: "Select Clips Output Folder",
      });
      if (picked) {
        setDraft((d) => ({
          ...d,
          buffer: { ...d.buffer, clips_dir: picked },
        }));
      }
    } catch (e) {
      setErrMsg(String(e));
    }
  };

  const handlePickBufferFolder = async () => {
    try {
      const picked = await invoke<string | null>("pick_folder", {
        title: "Select Temporary Buffer Folder",
      });
      if (picked) {
        setDraft((d) => ({
          ...d,
          buffer: { ...d.buffer, ring_dir: picked },
        }));
      }
    } catch (e) {
      setErrMsg(String(e));
    }
  };

  const handlePickFfmpeg = async () => {
    try {
      const picked = await invoke<string | null>("pick_ffmpeg_binary");
      if (picked) {
        setDraft((d) => ({
          ...d,
          ffmpeg_path: picked,
        }));
      }
    } catch (e) {
      setErrMsg(String(e));
    }
  };

  const handleSave = async () => {
    const dupErr = findDuplicateHotkeys(draft.hotkeys);
    if (dupErr) {
      setTab("audio");
      setErrMsg(dupErr);
      return;
    }

    setSaving(true);
    setErrMsg(null);
    try {
      // The draft is a snapshot from when the dialog opened. Instant Replay can be toggled
      // (tray, hotkey) and webhooks are added/removed immediately while it is open, so take
      // those from the live config instead of writing stale values back.
      // No fallback to the snapshot: writing it back would silently undo whatever changed
      // since the dialog opened.
      const live = await invoke<AppConfig>("get_config").catch(() => null);
      if (!live) {
        setErrMsg("Could not read the current settings, so nothing was saved. Try again.");
        return;
      }
      const appLists = mergeAppLists(
        baseAppLists.current,
        {
          ignored: draft.video.ignored_game_executables ?? [],
          forced: draft.video.forced_game_executables ?? [],
        },
        {
          ignored: live.video.ignored_game_executables ?? [],
          forced: live.video.forced_game_executables ?? [],
        }
      );
      const finalDraft: AppConfig = {
        ...draft,
        replay_enabled: live.replay_enabled,
        // Changed from the editor's Export tab, not here.
        export_choices: live.export_choices,
        onboarding_completed: true,
        // The two app lists can change while this dialog is open or since the snapshot it
        // works on was taken (the recorder's control pipe): apply only what was edited here.
        video: {
          ...draft.video,
          ignored_game_executables: appLists.ignored,
          forced_game_executables: appLists.forced,
        },
        audio: {
          ...draft.audio,
          voice_app_executables: splitCsv(voiceAppsText),
        },
        privacy: {
          ...draft.privacy,
          blocked_executables: splitCsv(blockedExesText),
          blocked_title_substrings: splitCsv(blockedTitlesText),
        },
        upload: {
          ...draft.upload,
          discord_webhooks: live.upload.discord_webhooks,
        },
        ffmpeg_path: draft.ffmpeg_path?.trim() || null,
      };
      await invoke("set_autostart_enabled", { enabled: finalDraft.start_with_windows });
      await onSave(finalDraft);
      onClose();
    } catch (e) {
      setErrMsg(String(e));
    } finally {
      setSaving(false);
    }
  };

  const ignoredExes = draft.video.ignored_game_executables ?? [];
  const forcedExes = draft.video.forced_game_executables ?? [];
  const addForcedExe = async () => {
    if (resolvingForcedExe) return;
    // A bare name means every program called that; a pasted full path only that copy.
    let entry = parseExeEntry(forcedExeDraft);
    setForcedExeNote(null);
    if (!entry) {
      const typed = forcedExeDraft.trim().replace(/^"+|"+$/g, "").trim();
      setForcedExeError(
        !typed
          ? null
          : /^unknown(\.exe)?$/i.test(typed)
            ? '"unknown.exe" is what LumaClip calls every program Windows will not identify, so it cannot be listed.'
            : "Enter the game's .exe file name or its full path."
      );
      return;
    }
    if (isExePathEntry(entry)) {
      // Store the path the way Windows reports the running program (mapped or SUBST
      // drives and junctions resolved), and catch typos now: an entry that never matches
      // would give no sign of it.
      setResolvingForcedExe(true);
      try {
        const resolved = await invoke<ResolvedProgramPath>("resolve_program_path", { path: entry });
        entry = resolved.path;
        if (!resolved.verified) {
          setForcedExeNote(
            `Added as typed: ${entry} could not be checked (is the drive connected?). It only works if that is where Windows runs the game from.`
          );
        }
      } catch (e) {
        setForcedExeError(String(e));
        return;
      } finally {
        setResolvingForcedExe(false);
      }
    }
    const added = entry;
    const same = (a: string) => normalizeExeEntry(a) === normalizeExeEntry(added);
    setDraft((d) => {
      const forced = d.video.forced_game_executables ?? [];
      const ignored = d.video.ignored_game_executables ?? [];
      return {
        ...d,
        video: {
          ...d.video,
          forced_game_executables: forced.some(same) ? forced : [...forced, added],
          // An app cannot be both "always a game" and "ignored" (the ignore list would win).
          ignored_game_executables: ignored.filter((x) => !exeEntriesOverlap(x, added)),
        },
      };
    });
    setForcedExeError(null);
    setForcedExeDraft("");
  };

  return (
    <dialog
      ref={dialogRef}
      className="modal-box"
      aria-labelledby="settings-modal-title"
      onCancel={(e) => {
        e.preventDefault();
        if (!saving && !capturingKey) onClose();
      }}
    >
      <div className="editor-header">
        <strong id="settings-modal-title">LumaClip Settings</strong>
        <div style={{ display: "flex", alignItems: "center", gap: 8 }}>
          <button
            type="button"
            className="btn"
            style={{ padding: "4px 9px", fontSize: 11.5 }}
            onClick={() => {
              onClose();
              onOpenWizard();
            }}
          >
            <Sparkles size={12} /> Setup Wizard
          </button>
          <button
            type="button"
            className="btn btn-icon"
            aria-label="Close settings"
            onClick={onClose}
          >
            <X size={15} />
          </button>
        </div>
      </div>

      <div className="modal-body">
        <div className="tab-strip tab-strip-4" role="tablist" aria-label="Settings sections">
          <button
            type="button"
            role="tab"
            aria-selected={tab === "video"}
            className={`tab-btn ${tab === "video" ? "active" : ""}`}
            onClick={() => setTab("video")}
          >
            Video & Capture
          </button>
          <button
            type="button"
            role="tab"
            aria-selected={tab === "audio"}
            className={`tab-btn ${tab === "audio" ? "active" : ""}`}
            onClick={() => setTab("audio")}
          >
            Audio & Hotkeys
          </button>
          <button
            type="button"
            role="tab"
            aria-selected={tab === "buffer"}
            className={`tab-btn ${tab === "buffer" ? "active" : ""}`}
            onClick={() => setTab("buffer")}
          >
            Buffer & Privacy
          </button>
          <button
            type="button"
            role="tab"
            aria-selected={tab === "sharing"}
            className={`tab-btn ${tab === "sharing" ? "active" : ""}`}
            onClick={() => setTab("sharing")}
          >
            Sharing & System
          </button>
        </div>

        {tab === "video" && (
          <>
            <div className="panel-card">
              <div className="panel-label">Capture Basics</div>
              <div className="grid-2">
                <label className="field-row">
                  <span className="field-label-with-tip">
                    Monitor
                    <HelpTip
                      text="Choose which display LumaClip captures when a game isn't pinned to a specific window."
                      recommendation="Pick your main gaming monitor."
                    />
                  </span>
                  {hardware && hardware.monitors.length > 0 ? (
                    <select
                      value={draft.video.monitor_index}
                      onChange={(e) =>
                        setDraft({
                          ...draft,
                          video: { ...draft.video, monitor_index: Number(e.target.value) },
                        })
                      }
                    >
                      {hardware.monitors.map((m) => (
                        <option key={m.monitor_index} value={m.monitor_index}>
                          #{m.monitor_index + 1} · {m.width}x{m.height}@{m.refresh_hz}Hz{" "}
                          {m.is_hdr ? "(HDR)" : "(SDR)"}
                        </option>
                      ))}
                    </select>
                  ) : (
                    <NumberField
                      min={0}
                      max={8}
                      fallback={0}
                      style={{ width: 80 }}
                      value={draft.video.monitor_index}
                      onCommit={(n) =>
                        setDraft((d) => ({ ...d, video: { ...d.video, monitor_index: n } }))
                      }
                    />
                  )}
                </label>

                <label className="field-row">
                  <span className="field-label-with-tip">
                    Resolution
                    <HelpTip
                      text="Output video height. Native matches your game/monitor resolution without upscaling."
                      recommendation="Native (or 1440p to shrink 4K file sizes)."
                    />
                  </span>
                  <select
                    value={draft.video.resolution}
                    onChange={(e) =>
                      setDraft({
                        ...draft,
                        video: { ...draft.video, resolution: e.target.value as ResolutionPreset },
                      })
                    }
                  >
                    <option value="native">Native</option>
                    <option value="p2160">4K</option>
                    <option value="p1440">1440p</option>
                    <option value="p1080">1080p</option>
                  </select>
                </label>

                <label className="field-row">
                  <span className="field-label-with-tip">
                    Framerate
                    <HelpTip
                      text="Frames per second recorded to your clips. 120 FPS looks extra smooth in fast shooters but uses ~50% more space."
                      recommendation="60 FPS for most games; 120 FPS for competitive shooters."
                    />
                  </span>
                  <select
                    value={draft.video.fps}
                    onChange={(e) =>
                      setDraft({
                        ...draft,
                        video: { ...draft.video, fps: Number(e.target.value) },
                      })
                    }
                  >
                    <option value={60}>60 FPS</option>
                    <option value={120}>120 FPS</option>
                  </select>
                </label>

                <label className="field-row">
                  <span className="field-label-with-tip">
                    Quality
                    <HelpTip
                      text="How much bitrate a recording may use: more is sharper in fast scenes and makes larger files. The number on each choice is its limit for the size and frame rate chosen here. Custom lets you type the limit."
                      recommendation="Balanced for everyday clips; High or Maximum for footage you will edit or upload."
                    />
                  </span>
                  <select
                    value={draft.video.quality_tier}
                    onChange={(e) =>
                      setDraft({
                        ...draft,
                        video: { ...draft.video, quality_tier: e.target.value as QualityTier },
                      })
                    }
                  >
                    {QUALITY_STEPS.map((step) => (
                      <option key={step.tier} value={step.tier}>
                        {qualityStepLabel(
                          step,
                          recordingBitrateLimitMbps(draft.video, recordingHeight, step.tier)
                        )}
                      </option>
                    ))}
                    <option value="custom">Custom (Set The Bitrate)</option>
                  </select>
                </label>

                {draft.video.quality_tier === "custom" && (
                  <>
                    <label className="field-row">
                      <span className="field-label-with-tip">
                        Bitrate Limit (Mbps)
                        <HelpTip
                          text={`The most a recording may use, reached in busy scenes. ${MIN_CUSTOM_BITRATE_MBPS}–${MAX_CUSTOM_BITRATE_MBPS} Mbps; every 10 Mbps is up to about 72 MB per minute.`}
                          recommendation="At 1440p: 20 for everyday clips, 35–70 for footage you will edit or upload."
                        />
                      </span>
                      <NumberField
                        min={MIN_CUSTOM_BITRATE_MBPS}
                        max={MAX_CUSTOM_BITRATE_MBPS}
                        fallback={32}
                        style={{ width: 84 }}
                        value={draft.video.custom_max_bitrate_mbps}
                        onCommit={(n) =>
                          setDraft((d) => ({
                            ...d,
                            video: { ...d.video, custom_max_bitrate_mbps: n },
                          }))
                        }
                      />
                    </label>

                    <label className="field-row">
                      <span className="field-label-with-tip">
                        Quality Target (12–40)
                        <HelpTip
                          text="The picture quality the encoder aims for inside the bitrate limit. Lower numbers are sharper and use more of the limit: 26 is Balanced, 20 is High, 18 is Maximum."
                          recommendation="18–20 with a high bitrate limit, or the limit is rarely reached."
                        />
                      </span>
                      <NumberField
                        min={12}
                        max={40}
                        fallback={26}
                        style={{ width: 84 }}
                        value={draft.video.custom_cq}
                        onCommit={(n) =>
                          setDraft((d) => ({ ...d, video: { ...d.video, custom_cq: n } }))
                        }
                      />
                    </label>
                  </>
                )}

                <div
                  style={{
                    gridColumn: "1 / -1",
                    fontSize: 11.5,
                    lineHeight: 1.45,
                    color: "var(--text-secondary)",
                  }}
                >
                  {describeRecordingBitrate(draft, hardware)}
                  {draft.video.quality_tier === "custom" && draft.video.codec === "hevc10_bit" && (
                    <> With HEVC the limit is 30% above the number typed, to match AV1's picture.</>
                  )}
                  {draft.video.quality_tier !== "custom" &&
                    draft.video.resolution === "native" &&
                    draft.video.capture_mode === "wgc_game_window" && (
                      <>
                        {" "}
                        A game in a window smaller than the monitor is recorded at the window's
                        size, with the limit for that size.
                      </>
                    )}
                </div>

                {/* Each of the two dials has its sentence directly under it: Quality (how
                    large a clip may be) above, Priority (how hard the card works) here. */}
                <label className="field-row" style={{ gridColumn: "1 / -1" }}>
                  <span className="field-label-with-tip">
                    Priority
                    <HelpTip
                      text="What the recording favours when your game needs the whole graphics card. This is not the bitrate: Quality sets how large a clip may be, Priority sets how much work the card does on every frame to fill it."
                      recommendation="Game Performance. Before choosing Sharper Recording, move the Quality setting above up one step (more Mbps): that gains more, and costs your game next to nothing."
                    />
                  </span>
                  <select
                    value={encoderModeOf(draft.video)}
                    onChange={(e) =>
                      setDraft({
                        ...draft,
                        video: { ...draft.video, encoder_mode: e.target.value as EncoderMode },
                      })
                    }
                  >
                    {ENCODER_MODES.map((choice) => (
                      <option key={choice.mode} value={choice.mode}>
                        {encoderModeLabel(choice)}
                      </option>
                    ))}
                  </select>
                </label>

                <div
                  style={{
                    gridColumn: "1 / -1",
                    fontSize: 11.5,
                    lineHeight: 1.45,
                    color: "var(--text-secondary)",
                  }}
                >
                  {describeEncoderMode(draft.video)}
                </div>

                <label className="field-row">
                  <span className="field-label-with-tip">
                    Capture Mouse Cursor
                    <HelpTip
                      text="Include your Windows mouse pointer in recordings, in Game Window and in Full Monitor capture. Not drawn in Full Monitor capture of a rotated (portrait) display."
                      recommendation="OFF for gameplay; ON for desktop tutorials."
                    />
                  </span>
                  <input
                    type="checkbox"
                    checked={draft.video.capture_cursor}
                    onChange={(e) =>
                      setDraft({
                        ...draft,
                        video: { ...draft.video, capture_cursor: e.target.checked },
                      })
                    }
                  />
                </label>

                <label className="field-row">
                  <span className="field-label-with-tip">
                    Record Desktop (Not Just Games)
                    <HelpTip
                      text="When OFF, LumaClip stays in 0% GPU Standby until a game opens. Turn ON if you want Instant Replay active on your desktop."
                      recommendation="OFF so your GPU sleeps outside games."
                    />
                  </span>
                  <input
                    type="checkbox"
                    checked={draft.video.allow_desktop_recording}
                    onChange={(e) =>
                      setDraft({
                        ...draft,
                        video: { ...draft.video, allow_desktop_recording: e.target.checked },
                      })
                    }
                  />
                </label>
              </div>
            </div>

            <details className="advanced-accordion">
              <summary className="advanced-summary">
                <ChevronRight size={14} className="advanced-chevron" />
                <span>
                  Advanced Video & Detection Options
                  {[...ignoredExes, ...forcedExes].some(isUnidentifiedExeEntry) && (
                    <span style={{ color: "var(--accent-amber)", fontSize: 11.5 }}>
                      {" "}
                      (an app list entry needs attention)
                    </span>
                  )}
                </span>
              </summary>
              <div className="advanced-body">
                <div className="grid-2">
                  <label className="field-row">
                    <span className="field-label-with-tip">
                      Capture Engine
                      <HelpTip
                        text="Game Window locks directly onto your game so alt-tabbing never records Discord or your browser. Full Monitor records whatever is on screen."
                        recommendation="Game Window."
                      />
                    </span>
                    <select
                      value={draft.video.capture_mode}
                      onChange={(e) =>
                        setDraft({
                          ...draft,
                          video: { ...draft.video, capture_mode: e.target.value as CaptureMode },
                        })
                      }
                    >
                      <option value="wgc_game_window">Game Window (Survives Alt-Tab)</option>
                      <option value="dxgi_monitor">Full Monitor</option>
                    </select>
                  </label>

                  <label className="field-row">
                    <span className="field-label-with-tip">
                      Video Format
                      <HelpTip
                        text="AV1 produces smaller, sharper clips on RTX 40/50 GPUs. Choose HEVC only if older video editors won't open AV1."
                        recommendation="AV1."
                      />
                    </span>
                    <select
                      value={draft.video.codec}
                      onChange={(e) =>
                        setDraft({
                          ...draft,
                          video: { ...draft.video, codec: e.target.value as VideoCodec },
                        })
                      }
                    >
                      <option value="av110_bit">AV1 (Smallest + Best Quality)</option>
                      <option value="hevc10_bit">HEVC (Legacy Editor Compatibility)</option>
                    </select>
                  </label>

                  {encoderModeOf(draft.video) === "quality" && (
                    <label className="field-row">
                      <span className="field-label-with-tip">
                        Temporal AQ
                        <HelpTip
                          text="With the Sharper Recording priority: also moves detail towards the parts of the picture that stay still from frame to frame. A little sharper in slow scenes, and more work on the part of the graphics card your game renders with."
                          recommendation="OFF."
                        />
                      </span>
                      <input
                        type="checkbox"
                        checked={!draft.video.zero_cuda_contention}
                        onChange={(e) =>
                          setDraft({
                            ...draft,
                            video: { ...draft.video, zero_cuda_contention: !e.target.checked },
                          })
                        }
                      />
                    </label>
                  )}

                  <label className="field-row">
                    <span className="field-label-with-tip">
                      Dual-NVENC Split-Frame
                      <HelpTip
                        text="Lets the two hardware encoders of an RTX 4070 Ti / 4080 / 4090 / 5080 / 5090 share each frame. With the Game Performance priority that happens only where one encoder cannot keep up, such as 4K at 120 FPS; with Sharper Recording, from 1440p up. A split frame is a little less sharp, and a second encoder takes more video memory."
                        recommendation="ON."
                      />
                    </span>
                    <input
                      type="checkbox"
                      checked={draft.video.dual_nvenc_split_frame}
                      onChange={(e) =>
                        setDraft({
                          ...draft,
                          video: { ...draft.video, dual_nvenc_split_frame: e.target.checked },
                        })
                      }
                    />
                  </label>

                  <label className="field-row">
                    <span className="field-label-with-tip">
                      10-Bit SDR
                      <HelpTip
                        text="Records standard (non-HDR) games in 10-bit color to prevent sky/fog gradient banding and improve AV1 efficiency."
                        recommendation="ON."
                      />
                    </span>
                    <input
                      type="checkbox"
                      checked={draft.video.ten_bit_sdr}
                      onChange={(e) =>
                        setDraft({
                          ...draft,
                          video: { ...draft.video, ten_bit_sdr: e.target.checked },
                        })
                      }
                    />
                  </label>
                </div>

                <div style={{ display: "flex", flexDirection: "column", gap: 6 }}>
                  <span className="field-label-with-tip" style={{ fontSize: 11.5 }}>
                    Always Treat as a Game
                    <HelpTip
                      text="If LumaClip never starts recording a game (common for games built on Qt, CEF or Electron, or ones running windowed outside a Steam/Epic/Xbox library folder), add its .exe name here, or paste its full path to mean only that copy. It will be recorded whenever its window is open. Privacy Guard and the ignore list still take priority."
                      recommendation="Leave empty unless a game isn't detected."
                    />
                  </span>
                  <div style={{ display: "flex", gap: 6 }}>
                    <input
                      type="text"
                      style={{ flex: 1, minWidth: 0 }}
                      placeholder="MyGame.exe, or its full path"
                      aria-label="Executable name or full path to always treat as a game"
                      aria-invalid={forcedExeError ? true : undefined}
                      value={forcedExeDraft}
                      disabled={resolvingForcedExe}
                      onChange={(e) => {
                        setForcedExeDraft(e.target.value);
                        setForcedExeError(null);
                        setForcedExeNote(null);
                      }}
                      onKeyDown={(e) => {
                        if (e.key === "Enter") {
                          e.preventDefault();
                          void addForcedExe();
                        }
                      }}
                    />
                    <button
                      type="button"
                      className="btn"
                      disabled={!forcedExeDraft.trim() || resolvingForcedExe}
                      onClick={() => void addForcedExe()}
                    >
                      {resolvingForcedExe ? "Checking..." : "Add"}
                    </button>
                  </div>
                  {forcedExeError && (
                    <span role="alert" style={{ fontSize: 11.5, color: "#fb7185" }}>
                      {forcedExeError}
                    </span>
                  )}
                  {forcedExeNote && (
                    <span role="status" style={{ fontSize: 11.5, color: "var(--accent-amber)" }}>
                      {forcedExeNote}
                    </span>
                  )}
                  {forcedExes.some(isUnidentifiedExeEntry) && (
                    <span style={{ fontSize: 11.5, color: "var(--accent-amber)" }}>
                      "unknown.exe" is the name LumaClip gives every program Windows will not
                      identify. While it is on this list, every such window is recorded. Remove it.
                    </span>
                  )}
                  {forcedExes.length > 0 && (
                    <div style={{ display: "flex", gap: 6, flexWrap: "wrap" }}>
                      {forcedExes.map((exe) => (
                        <ExeEntryPill
                          key={exe}
                          entry={exe}
                          title={
                            isUnidentifiedExeEntry(exe)
                              ? "Remove: this forces every window whose program Windows will not identify to be recorded"
                              : `Stop forcing ${exe} to be treated as a game${
                                  isExePathEntry(exe) ? "" : " (applies to every program with this file name)"
                                }`
                          }
                          onRemove={() =>
                            setDraft((d) => ({
                              ...d,
                              video: {
                                ...d.video,
                                // Every spelling of it, or Save would bring one back.
                                forced_game_executables: (d.video.forced_game_executables ?? []).filter(
                                  (x) => normalizeExeEntry(x) !== normalizeExeEntry(exe)
                                ),
                              },
                            }))
                          }
                        />
                      ))}
                    </div>
                  )}
                </div>

                {ignoredExes.length > 0 && (
                  <div style={{ display: "flex", flexDirection: "column", gap: 6 }}>
                    <span style={{ fontSize: 11.5, color: "var(--text-secondary)" }}>
                      Ignored Non-Game Apps (click × to re-enable auto-detection):
                    </span>
                    <div style={{ display: "flex", gap: 6, flexWrap: "wrap" }}>
                      {ignoredExes.map((exe) => (
                        <ExeEntryPill
                          key={exe}
                          entry={exe}
                          title={
                            isUnidentifiedExeEntry(exe)
                              ? "Remove: this stops LumaClip detecting every game whose program Windows will not identify"
                              : `Remove ${exe} from the ignore list${
                                  isExePathEntry(exe) ? "" : " (applies to every program with this file name)"
                                }`
                          }
                          onRemove={() =>
                            setDraft((d) => ({
                              ...d,
                              video: {
                                ...d.video,
                                ignored_game_executables: (
                                  d.video.ignored_game_executables ?? []
                                ).filter((x) => normalizeExeEntry(x) !== normalizeExeEntry(exe)),
                              },
                            }))
                          }
                        />
                      ))}
                    </div>
                    {ignoredExes.some(isUnidentifiedExeEntry) && (
                      <span style={{ fontSize: 11.5, color: "var(--accent-amber)" }}>
                        "unknown.exe" is the name LumaClip gives every program Windows will not
                        identify, which includes most games with anti-cheat. While it is ignored,
                        none of them are detected. Remove it, and block the one window you meant
                        by its title under Privacy Guard instead.
                      </span>
                    )}
                  </div>
                )}
              </div>
            </details>
          </>
        )}

        {tab === "audio" && (
          <>
            <div className="panel-card">
              <div className="panel-label">Audio Tracks & Highlights</div>
              <div className="grid-2">
                <label className="field-row">
                  <span className="field-label-with-tip">
                    Game Audio
                    <HelpTip
                      text="Automatically isolates and records sound only from the active game onto its own timeline track."
                      recommendation="ON."
                    />
                  </span>
                  <input
                    type="checkbox"
                    checked={draft.audio.capture_game_track}
                    onChange={(e) =>
                      setDraft({
                        ...draft,
                        audio: { ...draft.audio, capture_game_track: e.target.checked },
                      })
                    }
                  />
                </label>

                <label className="field-row">
                  <span className="field-label-with-tip">
                    Voice Chat
                    <HelpTip
                      text="Separates Discord or TeamSpeak voices onto a dedicated track so you can mute or adjust teammates later."
                      recommendation="ON."
                    />
                  </span>
                  <input
                    type="checkbox"
                    checked={draft.audio.capture_voice_track}
                    onChange={(e) =>
                      setDraft({
                        ...draft,
                        audio: { ...draft.audio, capture_voice_track: e.target.checked },
                      })
                    }
                  />
                </label>

                <label className="field-row">
                  <span className="field-label-with-tip">
                    Microphone
                    <HelpTip
                      text="Records your microphone onto a separate lane with optional one-click noise reduction in the editor."
                      recommendation="ON."
                    />
                  </span>
                  <input
                    type="checkbox"
                    checked={draft.audio.capture_mic_track}
                    onChange={(e) =>
                      setDraft({
                        ...draft,
                        audio: { ...draft.audio, capture_mic_track: e.target.checked },
                      })
                    }
                  />
                </label>

                <label className="field-row">
                  <span className="field-label-with-tip">
                    Other Desktop Audio (Music & Browser)
                    <HelpTip
                      text="Captures Spotify, YouTube, or browser audio on a 4th track so you can mute copyrighted music before uploading."
                      recommendation="OFF unless you want background music recorded."
                    />
                  </span>
                  <input
                    type="checkbox"
                    checked={draft.audio.capture_other_desktop_track}
                    onChange={(e) =>
                      setDraft({
                        ...draft,
                        audio: { ...draft.audio, capture_other_desktop_track: e.target.checked },
                      })
                    }
                  />
                </label>
              </div>

              {draft.audio.capture_mic_track && (
                <label className="field-row">
                  <span>Microphone Device</span>
                  <select
                    style={{ maxWidth: 380 }}
                    value={draft.audio.mic_device_id ?? ""}
                    onChange={(e) =>
                      setDraft({
                        ...draft,
                        audio: {
                          ...draft.audio,
                          mic_device_id: e.target.value ? e.target.value : null,
                        },
                      })
                    }
                  >
                    <option value="">System Default Microphone</option>
                    {mics.map((mic) => (
                      <option key={mic.id} value={mic.id}>
                        {mic.name} {mic.is_default ? "(Default)" : ""}
                      </option>
                    ))}
                  </select>
                </label>
              )}

              <div className="grid-2">
                <label className="field-row">
                  <span className="field-label-with-tip">
                    Auto-Highlight Pins
                    <HelpTip
                      text="Automatically drops timeline markers whenever loud audio moments (explosions, cheering, callouts) occur."
                      recommendation="ON."
                    />
                  </span>
                  <input
                    type="checkbox"
                    checked={draft.audio.auto_highlight_audio_spikes}
                    onChange={(e) =>
                      setDraft({
                        ...draft,
                        audio: { ...draft.audio, auto_highlight_audio_spikes: e.target.checked },
                      })
                    }
                  />
                </label>

                {draft.audio.auto_highlight_audio_spikes && (
                  <label className="field-row">
                    <span className="field-label-with-tip">
                      Sensitivity
                      <HelpTip
                        text="How loud a moment must be to drop an automatic highlight pin."
                        recommendation="Medium."
                      />
                    </span>
                    <select
                      value={spikeSensitivityValue(draft.audio.spike_threshold_db)}
                      onChange={(e) =>
                        setDraft({
                          ...draft,
                          audio: {
                            ...draft.audio,
                            spike_threshold_db: sensitivityToDb(
                              e.target.value as "low" | "medium" | "high"
                            ),
                          },
                        })
                      }
                    >
                      <option value="low">Low (Only Very Loud Peaks)</option>
                      <option value="medium">Medium (Recommended)</option>
                      <option value="high">High (More Frequent Pins)</option>
                    </select>
                  </label>
                )}
              </div>

              <details className="advanced-accordion">
                <summary className="advanced-summary">
                  <ChevronRight size={14} className="advanced-chevron" />
                  <span>Advanced Audio Settings</span>
                </summary>
                <div className="advanced-body">
                  <label className="field-row">
                    <span className="field-label-with-tip">
                      Voice Chat Apps
                      <HelpTip
                        text="Comma-separated executable names isolated onto the Voice Chat track."
                        recommendation="Discord.exe, DiscordPTB.exe, DiscordCanary.exe, ts3client_win64.exe"
                      />
                    </span>
                    <input
                      type="text"
                      style={{ width: 320 }}
                      value={voiceAppsText}
                      onChange={(e) => setVoiceAppsText(e.target.value)}
                    />
                  </label>

                  <label className="field-row">
                    <span className="field-label-with-tip">
                      Audio Bitrate
                      <HelpTip
                        text="AAC encoding quality per track. 192 kbps is transparent for games and voice."
                        recommendation="192 kbps."
                      />
                    </span>
                    <select
                      value={draft.audio.aac_bitrate_kbps}
                      onChange={(e) =>
                        setDraft({
                          ...draft,
                          audio: { ...draft.audio, aac_bitrate_kbps: Number(e.target.value) },
                        })
                      }
                    >
                      <option value={128}>128 kbps</option>
                      <option value={192}>192 kbps (Recommended)</option>
                      <option value={256}>256 kbps</option>
                      <option value={320}>320 kbps</option>
                    </select>
                  </label>
                </div>
              </details>
            </div>

            <div className="panel-card">
              <div className="field-row">
                <span className="field-label-with-tip">
                  <span className="panel-label">Global Hotkeys</span>
                  <HelpTip
                    text="Works while playing fullscreen games. Single keys work for F1–F12, PageUp/Down, Insert, Home, End, Pause, and Numpad 0–9. A key that another action already has is swapped with it."
                    recommendation="F9 / F10 or Alt+F9 / Alt+F10."
                  />
                </span>
                <button
                  type="button"
                  className="btn"
                  style={{ padding: "3px 8px", fontSize: 11 }}
                  onClick={() => {
                    setHotkeyNotice(null);
                    setDraft((d) => ({
                      ...d,
                      hotkeys: {
                        save_replay: "Alt+F10",
                        drop_marker: "Alt+F9",
                        toggle_manual_record: "Alt+F8",
                        toggle_replay: null,
                        take_screenshot: "Alt+F1",
                      },
                    }));
                  }}
                >
                  Reset Defaults
                </button>
              </div>
              <div className="field-row">
                <span>Save Instant Replay</span>
                <button
                  type="button"
                  className={`btn hotkey-btn ${capturingKey === "save_replay" ? "recording" : ""}`}
                  onClick={() => {
                    setHotkeyNotice(null);
                    setCapturingKey("save_replay");
                  }}
                >
                  <span>
                    {capturingKey === "save_replay"
                      ? "Press key..."
                      : draft.hotkeys.save_replay}
                  </span>
                  <Keyboard size={12} />
                </button>
              </div>
              <div className="field-row">
                <span>Drop Highlight Pin</span>
                <button
                  type="button"
                  className={`btn hotkey-btn ${capturingKey === "drop_marker" ? "recording" : ""}`}
                  onClick={() => {
                    setHotkeyNotice(null);
                    setCapturingKey("drop_marker");
                  }}
                >
                  <span>
                    {capturingKey === "drop_marker"
                      ? "Press key..."
                      : draft.hotkeys.drop_marker}
                  </span>
                  <Keyboard size={12} />
                </button>
              </div>
              <div className="field-row">
                <span>Toggle Manual Recording</span>
                <button
                  type="button"
                  className={`btn hotkey-btn ${
                    capturingKey === "toggle_manual_record" ? "recording" : ""
                  }`}
                  onClick={() => {
                    setHotkeyNotice(null);
                    setCapturingKey("toggle_manual_record");
                  }}
                >
                  <span>
                    {capturingKey === "toggle_manual_record"
                      ? "Press key..."
                      : draft.hotkeys.toggle_manual_record}
                  </span>
                  <Keyboard size={12} />
                </button>
              </div>
              <div className="field-row">
                <span>Toggle Instant Replay ON/OFF (Optional)</span>
                <div style={{ display: "flex", gap: 4 }}>
                  <button
                    type="button"
                    className={`btn hotkey-btn ${
                      capturingKey === "toggle_replay" ? "recording" : ""
                    }`}
                    onClick={() => {
                      setHotkeyNotice(null);
                      setCapturingKey("toggle_replay");
                    }}
                  >
                    <span>
                      {capturingKey === "toggle_replay"
                        ? "Press key..."
                        : draft.hotkeys.toggle_replay || "Not Set"}
                    </span>
                    <Keyboard size={12} />
                  </button>
                  {draft.hotkeys.toggle_replay && (
                    <button
                      type="button"
                      className="btn btn-icon"
                      title="Clear hotkey"
                      aria-label="Clear toggle replay hotkey"
                      onClick={() =>
                        setDraft((d) => ({
                          ...d,
                          hotkeys: { ...d.hotkeys, toggle_replay: null },
                        }))
                      }
                    >
                      <X size={12} />
                    </button>
                  )}
                </div>
              </div>
              <div className="field-row">
                <span>Take Screenshot (Optional)</span>
                <div style={{ display: "flex", gap: 4 }}>
                  <button
                    type="button"
                    className={`btn hotkey-btn ${
                      capturingKey === "take_screenshot" ? "recording" : ""
                    }`}
                    onClick={() => {
                      setHotkeyNotice(null);
                      setCapturingKey("take_screenshot");
                    }}
                  >
                    <span>
                      {capturingKey === "take_screenshot"
                        ? "Press key..."
                        : draft.hotkeys.take_screenshot || "Not Set"}
                    </span>
                    <Keyboard size={12} />
                  </button>
                  {draft.hotkeys.take_screenshot && (
                    <button
                      type="button"
                      className="btn btn-icon"
                      title="Clear hotkey"
                      aria-label="Clear take screenshot hotkey"
                      onClick={() =>
                        setDraft((d) => ({
                          ...d,
                          hotkeys: { ...d.hotkeys, take_screenshot: null },
                        }))
                      }
                    >
                      <X size={12} />
                    </button>
                  )}
                </div>
              </div>
              {hotkeyNotice && (
                <div style={{ fontSize: 11.5, color: "var(--accent-amber)" }}>{hotkeyNotice}</div>
              )}
            </div>
          </>
        )}

        {tab === "buffer" && (
          <>
            {((unsaved?.count ?? 0) > 0 || unsavedNote) && (
              <div className="panel-card" style={{ borderColor: "rgba(245, 158, 11, 0.45)" }}>
                <div className="panel-label">Recordings That Could Not Be Saved</div>
                {unsaved && unsaved.count > 0 && (
                  <span style={{ fontSize: 11.5, color: "var(--text-secondary)" }}>
                    {unsaved.count === 1 ? "1 recording" : `${unsaved.count} recordings`} (
                    {formatBytes(unsaved.total_bytes)}) could not be turned into{" "}
                    {unsaved.count === 1 ? "a clip" : "clips"} after several attempts. LumaClip
                    has stopped trying and kept the data. It tries once more by itself after an
                    update; Try Again makes another attempt now, for example after freeing disk
                    space. Delete the files to free the space.
                  </span>
                )}
                {unsavedNote && (
                  <span role="status" style={{ fontSize: 11.5, color: "var(--accent-amber)" }}>
                    {unsavedNote}
                  </span>
                )}
                {unsaved && unsaved.count > 0 && (
                  <div style={{ display: "flex", gap: 6 }}>
                    <button
                      type="button"
                      className="btn"
                      disabled={retryingUnsaved}
                      onClick={() => void retryUnsaved()}
                    >
                      {retryingUnsaved ? "Saving..." : "Try Again"}
                    </button>
                    <button
                      type="button"
                      className="btn"
                      title={unsaved.folders.join("\n")}
                      onClick={() =>
                        invoke("open_unsaved_recordings_folder").catch((e) => setErrMsg(String(e)))
                      }
                    >
                      <FolderOpen size={13} /> Open Folder
                    </button>
                  </div>
                )}
              </div>
            )}
            <div className="panel-card">
              <div className="panel-label">Replay Buffer & Storage</div>
              <div className="grid-2">
                <label className="field-row">
                  <span className="field-label-with-tip">
                    Temporary Buffer Location
                    <HelpTip
                      text="Where rolling replay footage waits before you press Save. Disk keeps RAM under 25 MB; System RAM avoids SSD writes."
                      recommendation="SSD / Disk — Saves RAM."
                    />
                  </span>
                  <select
                    value={draft.buffer.storage_mode}
                    onChange={(e) =>
                      setDraft({
                        ...draft,
                        buffer: { ...draft.buffer, storage_mode: e.target.value as RingStorageMode },
                      })
                    }
                  >
                    <option value="disk_circular">SSD / Disk — Saves RAM (Recommended)</option>
                    <option value="ram_only">System RAM — Zero SSD Writes</option>
                  </select>
                </label>

                <div style={{ display: "flex", flexDirection: "column", gap: 3 }}>
                  <label className="field-row">
                    <span className="field-label-with-tip">
                      Auto-Delete Old Clips Above (GB)
                      <HelpTip
                        text="Automatically cleans oldest unstarred replays once your folder exceeds this limit. Set 0 to disable auto-cleanup."
                        recommendation="50 GB (Starred ★ clips are never deleted)."
                      />
                    </span>
                    <NumberField
                      min={0}
                      max={2000}
                      fallback={0}
                      style={{ width: 90 }}
                      value={draft.buffer.max_unstarred_storage_gb}
                      onCommit={(n) =>
                        setDraft((d) => ({
                          ...d,
                          buffer: { ...d.buffer, max_unstarred_storage_gb: n },
                        }))
                      }
                    />
                  </label>
                  <div style={{ fontSize: 11, color: "var(--text-muted)" }}>
                    Starred ★ clips are always protected · 0 = off
                  </div>
                </div>
              </div>

              <div className="duration-control-block">
                <div className="field-row" style={{ flexWrap: "wrap" }}>
                  <span className="field-label-with-tip">
                    Replay Length (15s–20m)
                    <HelpTip
                      text="How far back Instant Replay saves when you press your Save hotkey."
                      recommendation="2 minutes (120s)."
                    />
                  </span>
                  <div style={{ display: "flex", alignItems: "center", gap: 8, flexWrap: "wrap" }}>
                    <div className="duration-preset-row" role="group" aria-label="Replay duration presets">
                      {REPLAY_DURATION_PRESETS.map((p) => (
                        <button
                          key={p.secs}
                          type="button"
                          className={`duration-preset-pill ${
                            draft.buffer.replay_duration_secs === p.secs ? "active" : ""
                          }`}
                          onClick={() =>
                            setDraft({
                              ...draft,
                              buffer: { ...draft.buffer, replay_duration_secs: p.secs },
                            })
                          }
                        >
                          {p.label}
                        </button>
                      ))}
                    </div>
                    <NumberField
                      ariaLabel="Replay Length in seconds"
                      min={MIN_REPLAY_DURATION_SECS}
                      max={MAX_REPLAY_DURATION_SECS}
                      fallback={120}
                      style={{ width: 78 }}
                      value={draft.buffer.replay_duration_secs}
                      onCommit={(n) =>
                        setDraft((d) => ({
                          ...d,
                          buffer: { ...d.buffer, replay_duration_secs: n },
                        }))
                      }
                    />
                    <span className="ring-estimate-badge">
                      ~{formatBytes(estimateRingFootprintBytes(draft, hardware))}{" "}
                      {draft.buffer.storage_mode === "ram_only" ? "RAM" : "on disk"}
                    </span>
                  </div>
                </div>
              </div>

              <div className="field-row">
                <span>Clips Output Folder</span>
                <div style={{ display: "flex", gap: 6, flex: 1, maxWidth: 440 }}>
                  <input
                    type="text"
                    style={{ flex: 1 }}
                    value={draft.buffer.clips_dir}
                    onChange={(e) =>
                      setDraft({
                        ...draft,
                        buffer: { ...draft.buffer, clips_dir: e.target.value },
                      })
                    }
                  />
                  <button type="button" className="btn" onClick={handlePickClipsFolder}>
                    <FolderOpen size={13} /> Browse...
                  </button>
                </div>
              </div>

              {draft.buffer.storage_mode === "disk_circular" && (
                <div className="field-row">
                  <span className="field-label-with-tip">
                    Temporary Buffer Folder
                    <HelpTip
                      text="Optional custom folder for the rolling buffer scratch file (useful if your C: drive is small)."
                      recommendation="Leave blank to use default LocalAppData cache."
                    />
                  </span>
                  <div style={{ display: "flex", gap: 6, flex: 1, maxWidth: 440 }}>
                    <input
                      type="text"
                      style={{ flex: 1 }}
                      placeholder="Default (LocalAppData cache)"
                      value={draft.buffer.ring_dir ?? ""}
                      onChange={(e) =>
                        setDraft({
                          ...draft,
                          buffer: {
                            ...draft.buffer,
                            ring_dir: e.target.value.trim() ? e.target.value : null,
                          },
                        })
                      }
                    />
                    <button type="button" className="btn" onClick={handlePickBufferFolder}>
                      <FolderOpen size={13} /> Browse...
                    </button>
                  </div>
                </div>
              )}
            </div>

            <div className="panel-card">
              <div className="field-row">
                <span className="field-label-with-tip">
                  <span className="panel-label">Privacy Guard</span>
                  <HelpTip
                    text="Automatically pauses recording whenever password managers or private browser windows are on screen."
                    recommendation="ON."
                  />
                </span>
              </div>
              <label className="field-row">
                <span>Pause Capture on Sensitive Windows</span>
                <input
                  type="checkbox"
                  checked={draft.privacy.enabled}
                  onChange={(e) =>
                    setDraft({
                      ...draft,
                      privacy: { ...draft.privacy, enabled: e.target.checked },
                    })
                  }
                />
              </label>
              {draft.privacy.enabled && (
                <>
                  <label className="field-row">
                    <span>Blocked Apps</span>
                    <input
                      type="text"
                      style={{ width: 380 }}
                      value={blockedExesText}
                      onChange={(e) => setBlockedExesText(e.target.value)}
                    />
                  </label>
                  <label className="field-row">
                    <span>Blocked Window Titles</span>
                    <input
                      type="text"
                      style={{ width: 380 }}
                      value={blockedTitlesText}
                      onChange={(e) => setBlockedTitlesText(e.target.value)}
                    />
                  </label>
                </>
              )}
            </div>
          </>
        )}

        {tab === "sharing" && (
          <>
            <div className="panel-card">
              <div className="panel-label">Discord Webhooks & Defaults</div>
              <div className="grid-2">
                <label className="field-row">
                  <span className="field-label-with-tip">
                    Default Discord Size Cap
                    <HelpTip
                      text="Automatically fits clip bitrate and resolution under your Discord server upload limit."
                      recommendation="10 MB for free Discord accounts; 50 MB for Nitro Basic; 100 MB for a fully boosted server."
                    />
                  </span>
                  <select
                    value={draft.upload.default_discord_limit_mb}
                    onChange={(e) =>
                      setDraft({
                        ...draft,
                        upload: {
                          ...draft.upload,
                          default_discord_limit_mb: Number(e.target.value),
                        },
                      })
                    }
                  >
                    <option value={10}>10 MB (Free)</option>
                    <option value={20}>20 MB</option>
                    <option value={25}>25 MB</option>
                    <option value={50}>50 MB (Nitro Basic)</option>
                    <option value={100}>100 MB (Boosted server)</option>
                    {!SIZE_CHOICES_MB.includes(draft.upload.default_discord_limit_mb) && (
                      // A size from an earlier version (500 MB) or typed into the settings
                      // file: shown and kept until another one is picked.
                      <option value={draft.upload.default_discord_limit_mb}>
                        {draft.upload.default_discord_limit_mb} MB
                      </option>
                    )}
                  </select>
                </label>

                <label className="field-row">
                  <span className="field-label-with-tip">
                    Use AV1 for Discord Exports
                    <HelpTip
                      text="AV1 packs sharper detail into 10 MB clips. Turn OFF if mobile/older Discord clients don't play AV1."
                      recommendation="OFF for maximum compatibility; ON for desktop Discord."
                    />
                  </span>
                  <input
                    type="checkbox"
                    checked={draft.upload.default_discord_use_av1}
                    onChange={(e) =>
                      setDraft({
                        ...draft,
                        upload: {
                          ...draft.upload,
                          default_discord_use_av1: e.target.checked,
                        },
                      })
                    }
                  />
                </label>
              </div>

              <div style={{ display: "flex", gap: 6 }}>
                <input
                  type="text"
                  placeholder="Channel Name"
                  value={whName}
                  onChange={(e) => setWhName(e.target.value)}
                  style={{ width: 150 }}
                />
                <input
                  type="password"
                  placeholder="https://discord.com/api/webhooks/..."
                  value={whUrl}
                  onChange={(e) => setWhUrl(e.target.value)}
                  style={{ flex: 1 }}
                />
                <button type="button" className="btn" onClick={addWebhook}>
                  <Plus size={13} /> Add
                </button>
              </div>

              {draft.upload.discord_webhooks.map((w) => (
                <div key={w.id} className="field-row" style={{ padding: "2px 4px" }}>
                  <span>{w.name}</span>
                  <button
                    type="button"
                    className="btn btn-icon btn-danger"
                    aria-label={`Remove webhook ${w.name}`}
                    onClick={() => removeWebhook(w.id)}
                  >
                    <Trash2 size={12} />
                  </button>
                </div>
              ))}
            </div>

            <div className="panel-card">
              <div className="panel-label">System</div>
              <label className="field-row">
                <span className="field-label-with-tip">
                  Start automatically with Windows
                  <HelpTip
                    text="Launches LumaClip quietly in your system tray at logon with 0 MB Studio window RAM until opened."
                    recommendation="OFF unless you want Instant Replay ready right after boot."
                  />
                </span>
                <input
                  type="checkbox"
                  checked={draft.start_with_windows}
                  onChange={(e) =>
                    setDraft({ ...draft, start_with_windows: e.target.checked })
                  }
                />
              </label>
              <label className="field-row">
                <span>Show Windows Notification on Replay Save</span>
                <input
                  type="checkbox"
                  checked={draft.show_save_toast}
                  onChange={(e) =>
                    setDraft({ ...draft, show_save_toast: e.target.checked })
                  }
                />
              </label>

              <details className="advanced-accordion">
                <summary className="advanced-summary">
                  <ChevronRight size={14} className="advanced-chevron" />
                  <span>Advanced Tooling</span>
                </summary>
                <div className="advanced-body">
                  <div className="field-row" style={{ flexWrap: "wrap" }}>
                    <span className="field-label-with-tip">
                      Custom FFmpeg Binary Path
                      <HelpTip
                        text="FFmpeg powers exports, trimming, thumbnails, and audio tracks. LumaClip auto-detects ffmpeg.exe on your PATH."
                        recommendation="Leave blank unless using a custom FFmpeg build."
                      />
                    </span>
                    <span
                      className={`pill ${ffmpegStatus?.found ? "pill-live" : "pill-warn"}`}
                      title={ffmpegStatus?.version ?? ffmpegStatus?.path ?? undefined}
                    >
                      {ffmpegStatus?.found ? (
                        <>
                          <CheckCircle2 size={11} /> FFmpeg Detected ✓
                        </>
                      ) : (
                        "FFmpeg Not Found"
                      )}
                    </span>
                  </div>
                  <div style={{ display: "flex", gap: 6 }}>
                    <input
                      type="text"
                      style={{ flex: 1 }}
                      placeholder="Auto-detect ffmpeg.exe on PATH"
                      value={draft.ffmpeg_path ?? ""}
                      onChange={(e) =>
                        setDraft({
                          ...draft,
                          ffmpeg_path: e.target.value ? e.target.value : null,
                        })
                      }
                    />
                    <button type="button" className="btn" onClick={handlePickFfmpeg}>
                      <FolderOpen size={13} /> Browse...
                    </button>
                  </div>

                  <div className="field-row" style={{ marginTop: 10 }}>
                    <span className="field-label-with-tip">
                      Troubleshooting Bundle
                      <HelpTip
                        text="Creates a sanitized .zip containing your GPU/monitor info, FFmpeg status, recent logs, and redacted config (usernames, webhooks, and OAuth client IDs stripped)."
                        recommendation="Attach when reporting an issue on GitHub."
                      />
                    </span>
                    <button
                      type="button"
                      className="btn"
                      disabled={exportingDiag}
                      onClick={async () => {
                        setExportingDiag(true);
                        setMsg(null);
                        setErrMsg(null);
                        try {
                          const zipPath = await invoke<string>("export_diagnostics_zip");
                          setMsg(`Diagnostics saved -> ${zipPath}`);
                        } catch (e) {
                          setErrMsg(`Diagnostics export failed: ${e}`);
                        } finally {
                          setExportingDiag(false);
                        }
                      }}
                    >
                      <Download size={13} />
                      {exportingDiag ? "Exporting..." : "Export Diagnostics"}
                    </button>
                  </div>
                </div>
              </details>
            </div>
          </>
        )}

        {msg && (
          <div className="status-text" style={{ color: "var(--accent-cyan)", fontSize: 12 }}>
            {msg}
          </div>
        )}
        {errMsg && (
          <div className="error-text" style={{ color: "#fb7185", fontSize: 12 }}>
            {errMsg}
          </div>
        )}
      </div>

      <div
        className="editor-header"
        style={{
          borderTop: "1px solid var(--border-hairline)",
          borderBottom: "none",
          justifyContent: "flex-end",
        }}
      >
        <button type="button" className="btn" disabled={saving} onClick={onClose}>
          Cancel
        </button>
        <button
          type="button"
          className="btn btn-primary"
          disabled={saving || resolvingForcedExe}
          onClick={handleSave}
        >
          {saving ? "Saving..." : "Save & Apply"}
        </button>
      </div>
    </dialog>
  );
}
