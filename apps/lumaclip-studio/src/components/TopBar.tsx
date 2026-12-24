import {
  AlertTriangle,
  BookmarkPlus,
  CircleDot,
  FolderOpen,
  Loader2,
  Pause,
  Play,
  Power,
  Radio,
  Save,
  Settings,
  Square,
  Volume2,
} from "lucide-react";
import type { DaemonTelemetry, RecorderState } from "../old-types";

interface TopBarProps {
  telemetry: DaemonTelemetry | null;
  savingReplay: boolean;
  togglingReplay: boolean;
  onToggleReplay: (enabled: boolean) => void;
  onSaveReplay: () => void;
  onTogglePause: () => void;
  onDropMarker: () => void;
  onToggleManualRecord: () => void;
  onOpenFolder: () => void;
  onOpenSettings: () => void;
}

function stateBadge(state: RecorderState): { label: string; className: string } {
  switch (state) {
    case "buffering":
      return { label: "BUFFERING", className: "pill-live" };
    case "manual_recording":
      return { label: "REC", className: "pill-rec" };
    case "paused":
      return { label: "PAUSED", className: "pill-paused" };
    case "privacy_blanked":
      return { label: "PRIVACY BLANKED", className: "pill-privacy" };
    case "off":
      return { label: "OFF", className: "pill-off" };
    case "idle":
    default:
      return { label: "IDLE", className: "pill-idle" };
  }
}

export function TopBar({
  telemetry,
  savingReplay,
  togglingReplay,
  onToggleReplay,
  onSaveReplay,
  onTogglePause,
  onDropMarker,
  onToggleManualRecord,
  onOpenFolder,
  onOpenSettings,
}: TopBarProps) {
  const codecLabel = telemetry?.codec === "hevc10_bit" ? "HEVC 10-BIT" : "AV1 10-BIT";
  const replayEnabled = telemetry?.replay_enabled ?? false;
  const isStandby =
    replayEnabled &&
    telemetry?.state === "idle" &&
    !telemetry.active_game &&
    telemetry.width === 0;
  const isCapturing = replayEnabled && (telemetry?.width ?? 0) > 0;
  const audioPeakDb = telemetry?.audio_peak_db ?? -96;
  const audioMeterPct = Math.max(0, Math.min(100, ((audioPeakDb + 60) / 60) * 100));
  const audioDbLabel = audioPeakDb <= -90 ? "-∞ dB" : `${audioPeakDb.toFixed(0)} dB`;
  const badge = telemetry ? stateBadge(telemetry.state) : stateBadge("off");
  const isPaused = telemetry?.state === "paused";
  const isManualRec = telemetry?.state === "manual_recording";
  const hasHotkeyWarnings = (telemetry?.hotkey_warnings?.length ?? 0) > 0;

  return (
    <header className="topbar">
      <div className="brand">
        <span
          className="brand-dot"
          style={{
            background: replayEnabled ? "var(--accent-cyan)" : "var(--text-muted)",
            boxShadow: replayEnabled ? "0 0 10px rgba(56, 189, 248, 0.75)" : "none",
          }}
        />
        <span>LUMACLIP</span>
        <span className="mono brand-sub" style={{ color: "var(--text-muted)", fontSize: 10.5 }}>
          RTX 40+
        </span>
      </div>

      {/* Prominent Instant Replay ON / OFF Toggle */}
      <button
        type="button"
        role="switch"
        aria-checked={replayEnabled}
        disabled={togglingReplay || !telemetry}
        className={`replay-switch ${replayEnabled ? "on" : "off"}`}
        title={
          replayEnabled
            ? "Instant Replay ON — click to disable (0% GPU/CPU/disk)"
            : "Instant Replay OFF — click to enable background capture"
        }
        onClick={() => onToggleReplay(!replayEnabled)}
      >
        <Power size={12} />
        <span className="mono">{replayEnabled ? "REPLAY ON" : "REPLAY OFF"}</span>
        <span className="replay-switch-track" aria-hidden="true">
          <span className="replay-switch-thumb" />
        </span>
      </button>

      <div className="telemetry-strip mono">
        {telemetry ? (
          replayEnabled ? (
            isStandby ? (
              <>
                <span className="pill pill-idle">STANDBY</span>
                <span className="telemetry-truncate" style={{ color: "var(--text-secondary)" }}>
                  Waiting for a game · 0% GPU/Disk
                </span>
                {hasHotkeyWarnings && (
                  <span className="pill pill-warn" title={telemetry.hotkey_warnings.join("\n")}>
                    <AlertTriangle size={11} /> Hotkey Conflict
                  </span>
                )}
              </>
            ) : (
              <>
                <span className={`pill ${badge.className}`}>
                  <Radio size={11} />
                  {badge.label}
                </span>
                <span className="telemetry-truncate" title={telemetry.active_game ?? "Desktop"}>
                  {telemetry.active_game ?? "Desktop"}
                </span>
                {isCapturing && (
                  <>
                    <span style={{ color: "var(--border-hairline)" }}>|</span>
                    <span style={{ whiteSpace: "nowrap" }}>
                      {`${telemetry.width}x${telemetry.height}@${telemetry.fps}`}
                    </span>
                    <span style={{ whiteSpace: "nowrap" }}>{codecLabel}</span>
                    {telemetry.is_hdr ? (
                      <span className="pill pill-hdr">
                        HDR {telemetry.current_peak_nits > 0 ? `${telemetry.current_peak_nits} NITS` : "PQ"}
                      </span>
                    ) : (
                      <span className="pill pill-sdr">SDR 10-BIT</span>
                    )}
                    <span
                      className="telemetry-metrics"
                      style={{ color: "var(--text-muted)", whiteSpace: "nowrap" }}
                      title="GPU: time to queue a frame's conversion. NVENC: time to encode a frame. VRAM: video memory the recorder holds on the graphics card (this window's own is not in it). BUF: seconds in the replay buffer."
                    >
                      {/* The least telling figure: next to the video memory it is shown only
                          where the window has room for both (styles.css). */}
                      <span
                        className={
                          (telemetry.gpu_vram_mb ?? 0) > 0 ? "telemetry-metric-wide" : undefined
                        }
                      >
                        GPU {telemetry.gpu_shader_ms.toFixed(2)}ms ·{" "}
                      </span>
                      NVENC {telemetry.nvenc_encode_ms.toFixed(1)}ms
                      {(telemetry.gpu_vram_mb ?? 0) > 0 && <> · VRAM {Math.round(telemetry.gpu_vram_mb)} MB</>} · BUF{" "}
                      {telemetry.buffered_secs}s
                    </span>
                    <span
                      className="audio-meter"
                      title={`Live Audio Peak: ${audioPeakDb.toFixed(1)} dB (${
                        telemetry.active_audio_tracks.length > 0
                          ? telemetry.active_audio_tracks.join(", ")
                          : "Audio"
                      })`}
                    >
                      <Volume2
                        size={12}
                        color={audioPeakDb > -55 ? "var(--accent-emerald)" : "var(--text-muted)"}
                      />
                      <span className="audio-meter-track" aria-hidden="true">
                        <span
                          className={`audio-meter-fill ${audioPeakDb > -6 ? "hot" : ""}`}
                          style={{ width: `${audioMeterPct}%` }}
                        />
                      </span>
                      <span className="audio-meter-db">{audioDbLabel}</span>
                    </span>
                  </>
                )}
                {hasHotkeyWarnings && (
                  <span className="pill pill-warn" title={telemetry.hotkey_warnings.join("\n")}>
                    <AlertTriangle size={11} /> Hotkey Conflict
                  </span>
                )}
              </>
            )
          ) : (
            <>
              <span className="pill pill-off">OFF</span>
              <span className="telemetry-truncate" style={{ color: "var(--text-muted)" }}>
                0% GPU / CPU / DISK · Toggle REPLAY ON when ready to game
              </span>
              {hasHotkeyWarnings && (
                <span className="pill pill-warn" title={telemetry.hotkey_warnings.join("\n")}>
                  <AlertTriangle size={11} /> Hotkey Conflict
                </span>
              )}
            </>
          )
        ) : (
          <span style={{ color: "var(--text-muted)" }}>Initializing capture engine...</span>
        )}
      </div>

      <div className="topbar-actions">
        <button
          type="button"
          className="btn btn-icon"
          disabled={!replayEnabled}
          title={isPaused ? "Resume Capture" : "Pause Capture"}
          aria-label={isPaused ? "Resume Capture" : "Pause Capture"}
          onClick={onTogglePause}
        >
          {isPaused ? <Play size={14} /> : <Pause size={14} />}
        </button>
        <button
          type="button"
          className="btn btn-icon"
          disabled={!replayEnabled}
          title="Drop Highlight Pin"
          aria-label="Drop Highlight Pin"
          onClick={onDropMarker}
        >
          <BookmarkPlus size={14} />
        </button>
        <button
          type="button"
          className={`btn ${isManualRec ? "btn-danger" : ""}`}
          disabled={!replayEnabled}
          title={isManualRec ? "Stop Manual Recording" : "Start Manual Recording"}
          onClick={onToggleManualRecord}
        >
          {isManualRec ? <Square size={12} /> : <CircleDot size={12} />}
          <span className="btn-compact-label">{isManualRec ? "Stop Rec" : "Rec"}</span>
        </button>

        <button
          type="button"
          className="btn btn-primary"
          disabled={!replayEnabled}
          // Busy while a replay is being saved, whoever asked for it: this button, the
          // hotkey or the tray menu. Not `disabled` for that: a save started by hotkey
          // would take the keyboard focus away from a button that had it.
          aria-busy={savingReplay}
          aria-disabled={savingReplay}
          // The text label is hidden in a narrow window: without these the button had no name.
          title={savingReplay ? "Saving Replay..." : "Save Replay"}
          aria-label={savingReplay ? "Saving Replay..." : "Save Replay"}
          onClick={() => {
            if (!savingReplay) onSaveReplay();
          }}
        >
          {savingReplay ? (
            <Loader2 size={13} className="icon-spin" aria-hidden="true" />
          ) : (
            <Save size={13} />
          )}
          <span className="btn-compact-label">
            {savingReplay ? "Saving..." : "Save Replay"}
          </span>
        </button>

        <button
          type="button"
          className="btn btn-icon"
          title="Open Clips Folder"
          aria-label="Open Clips Folder"
          onClick={onOpenFolder}
        >
          <FolderOpen size={15} />
        </button>
        <button
          type="button"
          className="btn btn-icon"
          title="Settings"
          aria-label="Settings"
          onClick={onOpenSettings}
        >
          <Settings size={15} />
        </button>
      </div>
    </header>
  );
}
