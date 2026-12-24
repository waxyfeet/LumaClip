import { invoke } from "@tauri-apps/api/core";
import {
  CheckCircle2,
  Cpu,
  FolderOpen,
  Keyboard,
  Mic,
  Monitor,
  Sparkles,
  Video,
  X,
} from "lucide-react";
import { useEffect, useRef, useState } from "react";
import {
  estimateRingFootprintBytes,
  expectedRecordingHeight,
  formatBytes,
  MAX_REPLAY_DURATION_SECS,
  MIN_REPLAY_DURATION_SECS,
  QUALITY_STEPS,
  qualityStepLabel,
  recordingBitrateLimitMbps,
  REPLAY_DURATION_PRESETS,
  type AppConfig,
  type AudioDeviceInfo,
  type HardwareCapabilities,
  type QualityTier,
  type ResolutionPreset,
  type VideoCodec,
  mergeConfigEdits,
} from "../old-types";
import {
  assignExclusiveHotkey,
  findDuplicateHotkeys,
  formatHotkeyFromEvent,
  type HotkeyField,
} from "../utils/hotkeys";
import { HelpTip } from "./HelpTip";
import { NumberField } from "./NumberField";

interface SetupWizardModalProps {
  config: AppConfig;
  replayEnabled: boolean;
  onClose: () => void;
  onComplete: (cfg: AppConfig, captureTestAfter: boolean) => Promise<void>;
}

export function SetupWizardModal({
  config,
  replayEnabled,
  onClose,
  onComplete,
}: SetupWizardModalProps) {
  const dialogRef = useRef<HTMLDialogElement | null>(null);
  const [step, setStep] = useState<0 | 1 | 2>(0);
  const [draft, setDraft] = useState<AppConfig>(() => structuredClone(config));
  // What `draft` started from. Not the `config` prop at save time: the window re-reads the
  // settings while this dialog is open (a saved replay is enough), and compared with that
  // every setting changed elsewhere would look like an edit made here.
  const baseConfig = useRef<AppConfig>(structuredClone(config));
  const draftRef = useRef(draft);
  draftRef.current = draft;
  const [hardware, setHardware] = useState<HardwareCapabilities | null>(null);
  const [hwError, setHwError] = useState<string | null>(null);
  const [mics, setMics] = useState<AudioDeviceInfo[]>([]);
  const [saving, setSaving] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [hotkeyNotice, setHotkeyNotice] = useState<string | null>(null);
  const [capturingKey, setCapturingKey] = useState<null | HotkeyField>(null);

  useEffect(() => {
    const dlg = dialogRef.current;
    if (dlg && !dlg.open) {
      dlg.showModal();
    }
  }, []);

  useEffect(() => {
    invoke<HardwareCapabilities>("get_system_hardware")
      .then((hw) => {
        setHardware(hw);
        if (!hw.supports_av1_10bit && hw.supports_hevc_10bit) {
          setDraft((d) => ({
            ...d,
            video: { ...d.video, codec: "hevc10_bit" },
          }));
        }
      })
      .catch((e) => setHwError(String(e)));

    invoke<AudioDeviceInfo[]>("list_audio_input_devices")
      .then(setMics)
      .catch(() => {});

    // Always start from the real Windows setting. On first run that is whatever the installer
    // wrote; assuming "off" here made finishing the wizard delete the installer's entry.
    invoke<boolean>("get_autostart_enabled")
      .then((enabled) => {
        setDraft((d) => ({ ...d, start_with_windows: enabled }));
      })
      .catch(() => {});
  }, []);

  useEffect(() => {
    if (!capturingKey) return;
    // See SettingsModal: registered hotkeys must be released to be capturable.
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
    const onPointerDown = () => setCapturingKey(null);
    window.addEventListener("keydown", onKeyDown, true);
    window.addEventListener("pointerdown", onPointerDown, true);
    return () => {
      window.removeEventListener("keydown", onKeyDown, true);
      window.removeEventListener("pointerdown", onPointerDown, true);
      void invoke("set_hotkeys_suspended", { suspended: false }).catch(() => {});
    };
  }, [capturingKey]);

  const handlePickFolder = async () => {
    try {
      const picked = await invoke<string | null>("pick_clips_folder");
      if (picked) {
        setDraft((d) => ({
          ...d,
          buffer: { ...d.buffer, clips_dir: picked },
        }));
      }
    } catch (e) {
      setError(String(e));
    }
  };

  const finishWizard = async (captureTestAfter: boolean) => {
    const dupErr = findDuplicateHotkeys(draft.hotkeys);
    if (dupErr) {
      setError(dupErr);
      return;
    }

    setSaving(true);
    setError(null);
    try {
      // The wizard works on the settings as they were when it opened. Only what was
      // changed here is applied, on top of the settings as they are now: saving the whole
      // snapshot would undo anything changed since (the app lists, for one).
      const live = await invoke<AppConfig>("get_config").catch(() => null);
      if (!live) {
        setError("Could not read the current settings, so nothing was saved. Try again.");
        return;
      }
      const finalCfg: AppConfig = {
        ...mergeConfigEdits(baseConfig.current, draft, live),
        onboarding_completed: true,
      };
      await invoke("set_autostart_enabled", { enabled: finalCfg.start_with_windows });
      await onComplete(finalCfg, captureTestAfter);
    } catch (e) {
      setError(String(e));
    } finally {
      setSaving(false);
    }
  };

  return (
    <dialog
      ref={dialogRef}
      className="modal-box"
      aria-labelledby="wizard-title"
      onCancel={(e) => {
        e.preventDefault();
        if (!saving && !capturingKey) onClose();
      }}
    >
      <div className="editor-header">
        <div style={{ display: "flex", alignItems: "center", gap: 8 }}>
          <Sparkles size={15} color="var(--accent-cyan)" />
          <strong id="wizard-title">LumaClip Quick Setup</strong>
        </div>
        <button
          type="button"
          className="btn btn-icon"
          aria-label="Close setup wizard"
          disabled={saving}
          onClick={onClose}
        >
          <X size={15} />
        </button>
      </div>

      <div className="modal-body">
        <div className="wizard-steps" role="tablist" aria-label="Setup steps">
          <button
            type="button"
            role="tab"
            aria-selected={step === 0}
            className={`wizard-step-pill ${step === 0 ? "active" : step > 0 ? "done" : ""}`}
            onClick={() => setStep(0)}
          >
            <Cpu size={13} /> 1. GPU & Displays
          </button>
          <button
            type="button"
            role="tab"
            aria-selected={step === 1}
            className={`wizard-step-pill ${step === 1 ? "active" : step > 1 ? "done" : ""}`}
            onClick={() => setStep(1)}
          >
            <Mic size={13} /> 2. Audio & Storage
          </button>
          <button
            type="button"
            role="tab"
            aria-selected={step === 2}
            className={`wizard-step-pill ${step === 2 ? "active" : ""}`}
            onClick={() => setStep(2)}
          >
            <Keyboard size={13} /> 3. Quality & Hotkeys
          </button>
        </div>

        {step === 0 && (
          <>
            <div className="panel-card">
              <div className="panel-label">Detected Hardware Acceleration</div>
              {hardware ? (
                <div style={{ display: "flex", flexDirection: "column", gap: 8 }}>
                  <div className="field-row">
                    <strong>{hardware.gpu_name}</strong>
                    <span className="mono" style={{ color: "var(--accent-cyan)" }}>
                      {(hardware.dedicated_vram_mb / 1024).toFixed(0)} GB VRAM
                    </span>
                  </div>
                  <div style={{ display: "flex", gap: 6, flexWrap: "wrap" }}>
                    <span className={`pill ${hardware.is_rtx_40_plus ? "pill-live" : "pill-warn"}`}>
                      {hardware.is_rtx_40_plus
                        ? "RTX 40+ Verified"
                        : hardware.supports_hevc_10bit
                        ? "RTX 20/30 · HEVC 10-Bit Auto"
                        : "Unsupported GPU"}
                    </span>
                    <span className={`pill ${hardware.supports_av1_10bit ? "pill-sdr" : "pill-idle"}`}>
                      {hardware.supports_av1_10bit ? "AV1 Hardware Encode" : "HEVC Fallback Active"}
                    </span>
                    <span className={`pill ${hardware.supports_split_frame ? "pill-hdr" : "pill-idle"}`}>
                      {hardware.supports_split_frame ? "Dual-NVENC Split-Frame" : "Single NVENC"}
                    </span>
                  </div>
                </div>
              ) : hwError ? (
                <div className="error-text" style={{ color: "#fb7185", fontSize: 12 }}>
                  Hardware probe notice: {hwError}
                </div>
              ) : (
                <div style={{ color: "var(--text-secondary)" }}>Probing NVIDIA GPU & displays...</div>
              )}
            </div>

            <div className="panel-card">
              <div className="field-row">
                <span className="field-label-with-tip">
                  <span className="panel-label">Primary Gaming Monitor</span>
                  <HelpTip
                    text="Select the monitor you play games on. LumaClip automatically locks onto game windows and supports full HDR."
                    recommendation="Select your main gaming display."
                  />
                </span>
              </div>
              {hardware && hardware.monitors.length > 0 && (
                <div style={{ display: "flex", flexDirection: "column", gap: 6 }}>
                  {hardware.monitors.map((m) => (
                    <label
                      key={m.monitor_index}
                      className="field-row"
                      style={{
                        padding: "7px 9px",
                        borderRadius: 6,
                        border:
                          draft.video.monitor_index === m.monitor_index
                            ? "1px solid var(--accent-cyan)"
                            : "1px solid var(--border-hairline)",
                        background: "var(--bg-elevated)",
                        cursor: "pointer",
                      }}
                    >
                      <span style={{ display: "flex", alignItems: "center", gap: 8 }}>
                        <input
                          type="radio"
                          name="wizard-monitor"
                          checked={draft.video.monitor_index === m.monitor_index}
                          onChange={() =>
                            setDraft((d) => ({
                              ...d,
                              video: { ...d.video, monitor_index: m.monitor_index },
                            }))
                          }
                        />
                        <Monitor size={13} />
                        <span className="mono">
                          #{m.monitor_index + 1} · {m.width}x{m.height}@{m.refresh_hz}Hz
                        </span>
                      </span>
                      <span className={`pill ${m.is_hdr ? "pill-hdr" : "pill-sdr"}`}>
                        {m.is_hdr
                          ? `HDR · ${Math.round(m.max_luminance_nits)} NITS`
                          : "SDR"}
                      </span>
                    </label>
                  ))}
                </div>
              )}
            </div>
          </>
        )}

        {step === 1 && (
          <>
            <div className="panel-card">
              <div className="field-row">
                <span className="field-label-with-tip">
                  <span className="panel-label">Multi-Track Audio</span>
                  <HelpTip
                    text="Each checked source records on its own separate audio lane so you can mute Discord or adjust your mic after saving."
                    recommendation="Game Audio + Voice Chat + Microphone ON."
                  />
                </span>
              </div>

              <div className="grid-2">
                <label className="field-row">
                  <span>Game Audio</span>
                  <input
                    type="checkbox"
                    checked={draft.audio.capture_game_track}
                    onChange={(e) =>
                      setDraft((d) => ({
                        ...d,
                        audio: { ...d.audio, capture_game_track: e.target.checked },
                      }))
                    }
                  />
                </label>
                <label className="field-row">
                  <span>Voice Chat</span>
                  <input
                    type="checkbox"
                    checked={draft.audio.capture_voice_track}
                    onChange={(e) =>
                      setDraft((d) => ({
                        ...d,
                        audio: { ...d.audio, capture_voice_track: e.target.checked },
                      }))
                    }
                  />
                </label>
                <label className="field-row">
                  <span>Microphone</span>
                  <input
                    type="checkbox"
                    checked={draft.audio.capture_mic_track}
                    onChange={(e) =>
                      setDraft((d) => ({
                        ...d,
                        audio: { ...d.audio, capture_mic_track: e.target.checked },
                      }))
                    }
                  />
                </label>
                <label className="field-row">
                  <span>Other Desktop Audio (Music & Browser)</span>
                  <input
                    type="checkbox"
                    checked={draft.audio.capture_other_desktop_track}
                    onChange={(e) =>
                      setDraft((d) => ({
                        ...d,
                        audio: { ...d.audio, capture_other_desktop_track: e.target.checked },
                      }))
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
                      setDraft((d) => ({
                        ...d,
                        audio: {
                          ...d.audio,
                          mic_device_id: e.target.value ? e.target.value : null,
                        },
                      }))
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
            </div>

            <div className="panel-card">
              <div className="panel-label">Clips Folder & Replay Length</div>
              <div className="field-row">
                <span>Clips Output Folder</span>
                <div style={{ display: "flex", gap: 6, flex: 1, maxWidth: 440 }}>
                  <input
                    type="text"
                    style={{ flex: 1 }}
                    value={draft.buffer.clips_dir}
                    onChange={(e) =>
                      setDraft((d) => ({
                        ...d,
                        buffer: { ...d.buffer, clips_dir: e.target.value },
                      }))
                    }
                  />
                  <button type="button" className="btn" onClick={handlePickFolder}>
                    <FolderOpen size={13} /> Browse...
                  </button>
                </div>
              </div>

              <div className="duration-control-block">
                <div className="field-row" style={{ flexWrap: "wrap" }}>
                  <span className="field-label-with-tip">
                    Replay Length (15s–20m)
                    <HelpTip
                      text="How many seconds of gameplay are saved when you hit your Save Replay hotkey."
                      recommendation="2 minutes (2m)."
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
                            setDraft((d) => ({
                              ...d,
                              buffer: { ...d.buffer, replay_duration_secs: p.secs },
                            }))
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
            </div>
          </>
        )}

        {step === 2 && (
          <>
            <div className="panel-card">
              <div className="panel-label">Video Quality</div>
              <div className="grid-2">
                <label className="field-row">
                  <span className="field-label-with-tip">
                    Resolution
                    <HelpTip
                      text="Native matches your game/monitor resolution. Lowering to 1440p or 1080p cuts file sizes further."
                      recommendation="Native."
                    />
                  </span>
                  <select
                    value={draft.video.resolution}
                    onChange={(e) =>
                      setDraft((d) => ({
                        ...d,
                        video: { ...d.video, resolution: e.target.value as ResolutionPreset },
                      }))
                    }
                  >
                    <option value="native">Native</option>
                    <option value="p2160">4K</option>
                    <option value="p1440">1440p</option>
                    <option value="p1080">1080p</option>
                  </select>
                </label>

                <label className="field-row">
                  <span>Framerate</span>
                  <select
                    value={draft.video.fps}
                    onChange={(e) =>
                      setDraft((d) => ({
                        ...d,
                        video: { ...d.video, fps: Number(e.target.value) },
                      }))
                    }
                  >
                    <option value={60}>60 FPS</option>
                    <option value={120}>120 FPS</option>
                  </select>
                </label>

                <label className="field-row">
                  <span className="field-label-with-tip">
                    Video Format
                    <HelpTip
                      text="AV1 gives the smallest files with top sharpness on RTX 40/50 GPUs. Choose HEVC only for older editors."
                      recommendation="AV1."
                    />
                  </span>
                  <select
                    value={draft.video.codec}
                    onChange={(e) =>
                      setDraft((d) => ({
                        ...d,
                        video: { ...d.video, codec: e.target.value as VideoCodec },
                      }))
                    }
                  >
                    <option value="av110_bit">AV1 (Recommended)</option>
                    <option value="hevc10_bit">HEVC</option>
                  </select>
                </label>

                <label className="field-row">
                  <span className="field-label-with-tip">
                    Quality
                    <HelpTip
                      text="How much bitrate a recording may use: more is sharper in fast scenes and makes larger files. The number on each choice is its limit for the size and frame rate chosen here."
                      recommendation="Balanced (Recommended)."
                    />
                  </span>
                  <select
                    value={draft.video.quality_tier}
                    onChange={(e) =>
                      setDraft((d) => ({
                        ...d,
                        video: { ...d.video, quality_tier: e.target.value as QualityTier },
                      }))
                    }
                  >
                    {QUALITY_STEPS.map((step) => (
                      <option key={step.tier} value={step.tier}>
                        {qualityStepLabel(
                          step,
                          recordingBitrateLimitMbps(
                            draft.video,
                            expectedRecordingHeight(draft, hardware),
                            step.tier
                          )
                        )}
                      </option>
                    ))}
                    {/* Custom uses the numbers typed in Settings; there are no fields for them here. */}
                    <option value="custom">
                      Custom ·{" "}
                      {recordingBitrateLimitMbps(
                        draft.video,
                        expectedRecordingHeight(draft, hardware),
                        "custom"
                      )}{" "}
                      Mbps (Set In Settings)
                    </option>
                  </select>
                </label>
              </div>
            </div>

            <div className="panel-card">
              <div className="field-row">
                <span className="field-label-with-tip">
                  <span className="panel-label">Global Hotkeys & Startup</span>
                  <HelpTip
                    text="Single keys work for F1–F12, PageUp/Down, Insert, Home, End, Pause, and Numpad 0–9. Duplicate keys swap automatically."
                    recommendation="Keep Alt+F10 or pick a single key like F9."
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
                    className={`btn hotkey-btn ${capturingKey === "toggle_replay" ? "recording" : ""}`}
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

              <label className="field-row" style={{ marginTop: 4 }}>
                <span>Enable Instant Replay immediately</span>
                <input
                  type="checkbox"
                  checked={draft.replay_enabled}
                  onChange={(e) =>
                    setDraft((d) => ({ ...d, replay_enabled: e.target.checked }))
                  }
                />
              </label>

              <label className="field-row">
                <span className="field-label-with-tip">
                  Start automatically with Windows
                  <HelpTip
                    text="Starts LumaClip quietly in your system tray at logon. Leave OFF if you prefer launching LumaClip manually."
                    recommendation="OFF (you can enable anytime in Settings)."
                  />
                </span>
                <input
                  type="checkbox"
                  checked={draft.start_with_windows}
                  onChange={(e) =>
                    setDraft((d) => ({ ...d, start_with_windows: e.target.checked }))
                  }
                />
              </label>
              <div style={{ fontSize: 11.5, color: "var(--text-muted)" }}>
                Engine status: {replayEnabled ? "Instant Replay ON" : "Instant Replay OFF"} · Game-Only Standby (0% GPU until a game starts)
              </div>
            </div>
          </>
        )}

        {error && (
          <div className="error-text" style={{ color: "#fb7185", fontSize: 12 }}>
            {error}
          </div>
        )}
      </div>

      <div
        className="editor-header"
        style={{
          borderTop: "1px solid var(--border-hairline)",
          borderBottom: "none",
          justifyContent: "space-between",
        }}
      >
        <div style={{ display: "flex", gap: 8 }}>
          {step > 0 && (
            <button
              type="button"
              className="btn"
              disabled={saving}
              onClick={() => setStep((s) => (s - 1) as 0 | 1 | 2)}
            >
              Back
            </button>
          )}
        </div>
        <div style={{ display: "flex", gap: 8 }}>
          {step < 2 ? (
            <button
              type="button"
              className="btn btn-primary"
              onClick={() => setStep((s) => (s + 1) as 0 | 1 | 2)}
            >
              Next
            </button>
          ) : (
            <>
              <button
                type="button"
                className="btn"
                disabled={saving}
                onClick={() => finishWizard(false)}
              >
                <CheckCircle2 size={14} /> {saving ? "Saving..." : "Finish Setup"}
              </button>
              <button
                type="button"
                className="btn btn-primary"
                disabled={saving}
                onClick={() => finishWizard(true)}
              >
                <Video size={14} /> {saving ? "Saving..." : "Save & Capture 4s Test Clip"}
              </button>
            </>
          )}
        </div>
      </div>
    </dialog>
  );
}
