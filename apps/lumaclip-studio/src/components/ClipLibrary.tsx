import {
  Activity,
  AlertTriangle,
  Ban,
  Film,
  Flame,
  Power,
  RefreshCw,
  Settings,
  Sparkles,
  Star,
  Trash2,
  Video,
  Volume2,
  X,
} from "lucide-react";
import { useEffect, useMemo, useRef, useState } from "react";
import {
  formatBytes,
  formatTimecode,
  type AppConfig,
  type ClipRecord,
  type DaemonTelemetry,
  type HardwareCapabilities,
} from "../types";

/**
 * Where the clip grid was scrolled to. The Library is taken off screen while the editor is
 * open and built again on the way back; without this it would come back at the top.
 */
let lastGridScrollTop = 0;

interface ClipLibraryProps {
  clips: ClipRecord[];
  /** False until the clip list has been read once: `clips` is empty, not "no clips". */
  libraryLoaded: boolean;
  /** Why the last read of the clip list failed; null when it worked. */
  libraryError: string | null;
  /** True while a refresh the user asked for is running. */
  libraryRetrying: boolean;
  /** False until the storage figures have been read once. */
  storageKnown: boolean;
  mediaBaseUrl: string;
  thumbVersions: Record<string, number>;
  telemetry: DaemonTelemetry | null;
  config: AppConfig | null;
  hardware: HardwareCapabilities | null;
  hardwareError: string | null;
  capturingTest: boolean;
  togglingReplay: boolean;
  selectedFilter: "all" | "hdr" | "starred" | string;
  search: string;
  unstarredBytes: number;
  capGb: number;
  onFilterChange: (f: string) => void;
  onSearchChange: (s: string) => void;
  onOpenClip: (clip: ClipRecord) => void;
  onRefreshLibrary: () => void;
  onOpenSettings: () => void;
  onToggleStar: (clip: ClipRecord) => void;
  onDeleteClip: (clip: ClipRecord) => void;
  onPruneStorage: () => void;
  onCaptureTestClip: () => void;
  onToggleReplay: (enabled: boolean) => void;
  onIgnoreGameExe: (exeName: string) => void;
}

export function ClipLibrary({
  clips,
  libraryLoaded,
  libraryError,
  libraryRetrying,
  storageKnown,
  mediaBaseUrl,
  thumbVersions,
  telemetry,
  config,
  hardware,
  hardwareError,
  capturingTest,
  togglingReplay,
  selectedFilter,
  search,
  unstarredBytes,
  capGb,
  onFilterChange,
  onSearchChange,
  onOpenClip,
  onRefreshLibrary,
  onOpenSettings,
  onToggleStar,
  onDeleteClip,
  onPruneStorage,
  onCaptureTestClip,
  onToggleReplay,
  onIgnoreGameExe,
}: ClipLibraryProps) {
  const searchRef = useRef<HTMLInputElement | null>(null);
  const [confirmDeleteId, setConfirmDeleteId] = useState<string | null>(null);
  const gridRef = useRef<HTMLDivElement | null>(null);
  const confirmBarRef = useRef<HTMLDivElement | null>(null);

  // The confirmation opens under its card: on the last visible row that is below the fold.
  useEffect(() => {
    if (confirmDeleteId) confirmBarRef.current?.scrollIntoView({ block: "nearest" });
  }, [confirmDeleteId]);

  useEffect(() => {
    const onKeyDown = (e: KeyboardEvent) => {
      if ((e.ctrlKey || e.metaKey) && e.key.toLowerCase() === "f") {
        e.preventDefault();
        searchRef.current?.focus();
        searchRef.current?.select();
      } else if (e.key === "F5") {
        e.preventDefault();
        onRefreshLibrary();
      }
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, [onRefreshLibrary]);

  const { games, hdrCount, starredCount, filtered } = useMemo(() => {
    const gameCounts = new Map<string, number>();
    let hdr = 0;
    let starred = 0;
    for (const c of clips) {
      gameCounts.set(c.game_name, (gameCounts.get(c.game_name) ?? 0) + 1);
      if (c.is_hdr) hdr += 1;
      if (c.starred) starred += 1;
    }
    const sortedGames = Array.from(gameCounts.entries()).sort((a, b) => b[1] - a[1]);

    const q = search.trim().toLowerCase();
    const list = clips.filter((c) => {
      if (selectedFilter === "hdr" && !c.is_hdr) return false;
      if (selectedFilter === "starred" && !c.starred) return false;
      if (
        selectedFilter !== "all" &&
        selectedFilter !== "hdr" &&
        selectedFilter !== "starred" &&
        c.game_name !== selectedFilter
      ) {
        return false;
      }
      if (q) {
        if (
          !c.title.toLowerCase().includes(q) &&
          !c.game_name.toLowerCase().includes(q)
        ) {
          return false;
        }
      }
      return true;
    });

    return { games: sortedGames, hdrCount: hdr, starredCount: starred, filtered: list };
  }, [clips, selectedFilter, search]);

  const capBytes = Math.max(1, capGb) * 1024 ** 3;
  const pct = Math.min(100, (unstarredBytes / capBytes) * 100);
  const saveHotkey = config?.hotkeys.save_replay ?? "Alt+F10";
  const toggleHotkey = config?.hotkeys.toggle_replay;
  const replayEnabled = telemetry?.replay_enabled ?? config?.replay_enabled ?? false;
  const isStandby =
    replayEnabled &&
    telemetry?.state === "idle" &&
    !telemetry.active_game &&
    telemetry.width === 0;
  const isCapturing = replayEnabled && (telemetry?.width ?? 0) > 0;
  const activeGameExe = telemetry?.active_game_exe?.trim() ?? "";
  const canIgnoreActiveApp =
    replayEnabled &&
    !isStandby &&
    activeGameExe.length > 0 &&
    activeGameExe.toLowerCase() !== "explorer.exe";
  const audioPeakDb = telemetry?.audio_peak_db ?? -96;
  const audioMeterPct = Math.max(0, Math.min(100, ((audioPeakDb + 60) / 60) * 100));
  const audioDbLabel = audioPeakDb <= -90 ? "-∞ dB" : `${audioPeakDb.toFixed(0)} dB`;

  return (
    <div className="workspace-body">
      <aside className="sidebar">
        <div>
          <div className="sidebar-section-title">Library</div>
          <button
            type="button"
            className={`nav-item ${selectedFilter === "all" ? "active" : ""}`}
            onClick={() => onFilterChange("all")}
          >
            <span style={{ display: "flex", alignItems: "center", gap: 7 }}>
              <Film size={14} /> All Clips
            </span>
            <span className="mono" style={{ fontSize: 11 }}>{libraryLoaded ? clips.length : "–"}</span>
          </button>
          <button
            type="button"
            className={`nav-item ${selectedFilter === "hdr" ? "active" : ""}`}
            onClick={() => onFilterChange("hdr")}
          >
            <span style={{ display: "flex", alignItems: "center", gap: 7 }}>
              <Sparkles size={14} color="var(--accent-amber)" /> HDR 10-Bit
            </span>
            <span className="mono" style={{ fontSize: 11 }}>{libraryLoaded ? hdrCount : "–"}</span>
          </button>
          <button
            type="button"
            className={`nav-item ${selectedFilter === "starred" ? "active" : ""}`}
            onClick={() => onFilterChange("starred")}
          >
            <span style={{ display: "flex", alignItems: "center", gap: 7 }}>
              <Star size={14} color="#fbbf24" /> Starred
            </span>
            <span className="mono" style={{ fontSize: 11 }}>{libraryLoaded ? starredCount : "–"}</span>
          </button>
        </div>

        <div style={{ flex: 1, overflowY: "auto" }}>
          <div className="sidebar-section-title">Games</div>
          {games.map(([game, count]) => (
            <button
              type="button"
              key={game}
              className={`nav-item ${selectedFilter === game ? "active" : ""}`}
              onClick={() => onFilterChange(game)}
            >
              <span style={{ overflow: "hidden", textOverflow: "ellipsis", whiteSpace: "nowrap" }}>
                {game}
              </span>
              <span className="mono" style={{ fontSize: 11 }}>{count}</span>
            </button>
          ))}
        </div>

        <div className="storage-box">
          <div className="field-row">
            <span style={{ fontSize: 11, color: "var(--text-secondary)" }}>Unstarred Cap</span>
            <span className="mono" style={{ fontSize: 11 }}>
              {!storageKnown
                ? "–"
                : capGb > 0
                ? `${formatBytes(unstarredBytes)} / ${capGb} GB`
                : `${formatBytes(unstarredBytes)} · auto-cleanup off`}
            </span>
          </div>
          {storageKnown && capGb > 0 && (
            <div className="storage-bar">
              <div className="storage-fill" style={{ width: `${pct}%` }} />
            </div>
          )}
          <button
            type="button"
            className="btn"
            style={{ fontSize: 11, padding: "4px 8px" }}
            disabled={capGb <= 0}
            title={
              capGb > 0
                ? "Delete the oldest unstarred clips until storage is under the cap"
                : "Auto-cleanup is off (cap is 0). Set a cap in Settings to use this."
            }
            onClick={onPruneStorage}
          >
            Clean Old Unstarred
          </button>
        </div>
      </aside>

      <section className="library-main">
        <div className="library-toolbar">
          <div style={{ display: "flex", alignItems: "center", gap: 10 }}>
            <h2 style={{ fontSize: 15, fontWeight: 600 }}>
              {selectedFilter === "all"
                ? "All Replays"
                : selectedFilter === "hdr"
                ? "HDR 10-Bit Replays"
                : selectedFilter === "starred"
                ? "Starred Highlights"
                : selectedFilter}
            </h2>
            {libraryLoaded && (
              <span className="mono" style={{ color: "var(--text-muted)", fontSize: 12 }}>
                {filtered.length} clips
              </span>
            )}
          </div>

          <div style={{ display: "flex", alignItems: "center", gap: 8 }}>
            <div className="search-wrap">
              <input
                ref={searchRef}
                className="search-input"
                type="text"
                aria-label="Search clips or games"
                placeholder="Search clips or games (Ctrl+F)..."
                value={search}
                onChange={(e) => onSearchChange(e.target.value)}
              />
              {search && (
                <button
                  type="button"
                  className="search-clear-btn"
                  aria-label="Clear search"
                  onClick={() => onSearchChange("")}
                >
                  <X size={13} />
                </button>
              )}
            </div>
            <button
              type="button"
              className="btn btn-icon"
              title="Refresh clip library (F5)"
              aria-label="Refresh clip library"
              onClick={onRefreshLibrary}
            >
              <RefreshCw size={14} />
            </button>
          </div>
        </div>

        {hardwareError && (
          <div
            className="status-banner"
            style={{
              borderColor: "rgba(251, 113, 133, 0.55)",
              background: "rgba(127, 29, 29, 0.22)",
            }}
          >
            <div style={{ display: "flex", alignItems: "center", gap: 10, minWidth: 0 }}>
              <AlertTriangle size={18} color="#fb7185" />
              <div style={{ display: "flex", flexDirection: "column", gap: 2, minWidth: 0 }}>
                <div style={{ fontSize: 12.5, fontWeight: 700, color: "#fecdd3" }}>
                  NVIDIA RTX GPU Not Detected — Capture Disabled
                </div>
                <div style={{ fontSize: 11.5, color: "rgba(254, 205, 211, 0.85)" }}>
                  LumaClip requires an NVIDIA RTX GPU (RTX 40+ for AV1 10-bit or RTX 20/30 for automatic HEVC 10-bit fallback). You can still browse existing clips or export diagnostics. ({hardwareError})
                </div>
              </div>
            </div>
            <button type="button" className="btn" onClick={onOpenSettings}>
              <Settings size={13} /> Open Settings / Diagnostics
            </button>
          </div>
        )}

        {/* Live Game & Instant Replay Status Banner */}
        <div className="status-banner">
          <div style={{ display: "flex", alignItems: "center", gap: 10, minWidth: 0 }}>
            <Activity
              size={18}
              color={
                !replayEnabled
                  ? "var(--text-muted)"
                  : isStandby
                  ? "var(--accent-cyan)"
                  : "var(--accent-emerald)"
              }
            />
            <div style={{ display: "flex", flexDirection: "column", gap: 2, minWidth: 0 }}>
              <div style={{ fontSize: 12.5, fontWeight: 600 }}>
                {replayEnabled
                  ? isStandby
                    ? "Standby — Waiting for a Game (0% GPU / NVENC / Disk)"
                    : telemetry?.active_game
                    ? `Capturing: ${telemetry.active_game}`
                    : "Capturing: Desktop"
                  : "Instant Replay is OFF (0% GPU / CPU / Disk)"}
              </div>
              <div className="mono" style={{ fontSize: 11, color: "var(--text-secondary)" }}>
                {replayEnabled && telemetry
                  ? isStandby
                    ? `Game-Only Standby active · Starts automatically when a game opens · Save: ${saveHotkey} · Pin: ${
                        config?.hotkeys.drop_marker ?? "Alt+F9"
                      }${toggleHotkey ? ` · Toggle: ${toggleHotkey}` : ""}`
                    : `Ring: ${telemetry.buffered_secs}s buffered · ${telemetry.ring_disk_mb.toFixed(
                        0
                      )} MB · Save: ${saveHotkey} · Pin: ${
                        config?.hotkeys.drop_marker ?? "Alt+F9"
                      }${toggleHotkey ? ` · Toggle: ${toggleHotkey}` : ""}`
                  : `Enable Instant Replay anytime (even mid-game) or click "Capture Test Clip" for an instant 4s GPU test`}
              </div>
              {telemetry && telemetry.hotkey_warnings.length > 0 && (
                <div style={{ fontSize: 11, color: "#fbbf24" }}>
                  {telemetry.hotkey_warnings.join(" · ")}
                </div>
              )}
            </div>
          </div>

          <div style={{ display: "flex", alignItems: "center", gap: 10 }}>
            {isCapturing && telemetry && (
              <div
                className="audio-meter mono"
                style={{
                  background: "var(--bg-obsidian)",
                  border: "1px solid var(--border-hairline)",
                  borderRadius: 6,
                  padding: "4px 8px",
                }}
                title={`Live Audio Peak: ${audioPeakDb.toFixed(1)} dB (${
                  telemetry.active_audio_tracks.length > 0
                    ? telemetry.active_audio_tracks.join(", ")
                    : "Audio"
                })`}
              >
                <Volume2
                  size={13}
                  color={audioPeakDb > -55 ? "var(--accent-emerald)" : "var(--text-muted)"}
                />
                <span style={{ fontSize: 10.5, color: "var(--text-muted)" }}>AUDIO</span>
                <span className="audio-meter-track wide" aria-hidden="true">
                  <span
                    className={`audio-meter-fill ${audioPeakDb > -6 ? "hot" : ""}`}
                    style={{ width: `${audioMeterPct}%` }}
                  />
                </span>
                <span className="audio-meter-db">{audioDbLabel}</span>
              </div>
            )}
            {canIgnoreActiveApp && (
              <button
                type="button"
                className="btn"
                title={`Add ${
                  telemetry?.active_game_path?.trim() || activeGameExe
                } to ignored apps and return to 0% GPU Standby`}
                onClick={() =>
                  // The path, so only this program is ignored, not every one with its name.
                  onIgnoreGameExe(telemetry?.active_game_path?.trim() || activeGameExe)
                }
              >
                <Ban size={13} /> Not a Game (Ignore)
              </button>
            )}
            {!replayEnabled && (
              <button
                type="button"
                className="btn btn-primary"
                disabled={togglingReplay}
                onClick={() => onToggleReplay(true)}
              >
                <Power size={12} /> Enable Replay
              </button>
            )}
            <button
              type="button"
              className="btn btn-amber"
              disabled={capturingTest}
              onClick={onCaptureTestClip}
            >
              <Video size={13} />
              {capturingTest ? "Capturing 4s Test..." : "Capture Test Clip"}
            </button>
          </div>
        </div>

        {/* A refresh failed after the list had been read: the last list stays, and says so. */}
        {libraryLoaded && libraryError && (
          <div
            className="status-banner"
            role="alert"
            style={{
              borderColor: "rgba(251, 113, 133, 0.55)",
              background: "rgba(127, 29, 29, 0.22)",
            }}
          >
            <div style={{ display: "flex", alignItems: "center", gap: 10, minWidth: 0 }}>
              <AlertTriangle size={18} color="#fb7185" />
              <div style={{ display: "flex", flexDirection: "column", gap: 2, minWidth: 0 }}>
                <div style={{ fontSize: 12.5, fontWeight: 700, color: "#fecdd3" }}>
                  Could not refresh the clip library
                </div>
                <div
                  className="selectable"
                  style={{
                    fontSize: 11.5,
                    color: "rgba(254, 205, 211, 0.85)",
                    wordBreak: "break-word",
                  }}
                >
                  This list is from the last time it could be read and may be out of date. (
                  {libraryError})
                </div>
              </div>
            </div>
            <button
              type="button"
              className="btn"
              disabled={libraryRetrying}
              onClick={onRefreshLibrary}
            >
              <RefreshCw size={13} /> {libraryRetrying ? "Trying Again..." : "Try Again"}
            </button>
          </div>
        )}

        {!libraryLoaded ? (
          <div
            style={{
              flex: 1,
              display: "flex",
              flexDirection: "column",
              alignItems: "center",
              justifyContent: "center",
              gap: 10,
              color: "var(--text-secondary)",
              padding: 24,
            }}
          >
            {libraryError ? (
              <div
                role="alert"
                style={{
                  display: "flex",
                  flexDirection: "column",
                  alignItems: "center",
                  gap: 10,
                }}
              >
                <AlertTriangle size={36} color="#fb7185" />
                <div style={{ fontSize: 15, fontWeight: 600, color: "var(--text-primary)" }}>
                  Could not load the clip library
                </div>
                <div style={{ maxWidth: 460, textAlign: "center", lineHeight: 1.5 }}>
                  The list of clips could not be read, so none can be shown. Recordings are kept
                  as files in your clips folder; the folder button in the top bar opens it.
                </div>
                <div
                  className="selectable mono"
                  style={{
                    maxWidth: 460,
                    textAlign: "center",
                    fontSize: 11.5,
                    color: "#fda4af",
                    wordBreak: "break-word",
                  }}
                >
                  {libraryError}
                </div>
                <button
                  type="button"
                  className="btn btn-primary"
                  disabled={libraryRetrying}
                  onClick={onRefreshLibrary}
                >
                  <RefreshCw size={13} /> {libraryRetrying ? "Trying Again..." : "Try Again"}
                </button>
              </div>
            ) : (
              <div role="status">Loading clips...</div>
            )}
          </div>
        ) : filtered.length === 0 ? (
          <div
            style={{
              flex: 1,
              display: "flex",
              flexDirection: "column",
              alignItems: "center",
              justifyContent: "center",
              gap: 10,
              color: "var(--text-secondary)",
              padding: 24,
            }}
          >
            <Flame size={36} color="var(--accent-cyan)" />
            <div style={{ fontSize: 15, fontWeight: 600, color: "var(--text-primary)" }}>
              {clips.length === 0 ? "No clips yet" : "No matching clips"}
            </div>
            <div style={{ maxWidth: 420, textAlign: "center", lineHeight: 1.5 }}>
              {clips.length === 0 ? (
                <>
                  Hit <span className="mono" style={{ color: "var(--accent-cyan)" }}>{saveHotkey}</span> while gaming, or click{" "}
                  <strong>Capture Test Clip</strong> above to record a quick 4-second RTX AV1 10-bit test clip right now.
                </>
              ) : (
                "Try clearing your search or switching library filters."
              )}
            </div>
          </div>
        ) : (
          <div
            className="clip-grid"
            ref={(el) => {
              // Only when the grid is put on screen, not on every redraw.
              if (el && gridRef.current !== el) {
                gridRef.current = el;
                el.scrollTop = lastGridScrollTop;
              }
            }}
            onScroll={(e) => {
              lastGridScrollTop = e.currentTarget.scrollTop;
            }}
          >
            {filtered.map((clip) => (
              <article key={clip.id} className="clip-card">
                <button
                  type="button"
                  className="clip-card-open-btn"
                  onClick={() => {
                    // Taken here too: the scroll event for the last movement may not
                    // have arrived yet.
                    if (gridRef.current) lastGridScrollTop = gridRef.current.scrollTop;
                    onOpenClip(clip);
                  }}
                >
                  <div className="clip-thumb-wrap">
                    {clip.thumbnail_path && mediaBaseUrl ? (
                      <img
                        className="clip-thumb"
                        src={`${mediaBaseUrl}/thumb/${clip.id}?v=${
                          thumbVersions[clip.id] ?? clip.file_size_bytes
                        }`}
                        alt={clip.title}
                        loading="lazy"
                      />
                    ) : (
                      <div className="clip-thumb-placeholder">
                        <Film size={26} />
                        <span className="mono" style={{ fontSize: 10.5 }}>
                          Generating preview...
                        </span>
                      </div>
                    )}

                    <div className="thumb-overlay-tl">
                      {clip.is_hdr ? (
                        <span className="pill pill-hdr">
                          HDR {clip.hdr_stats.max_cll > 0 ? `· ${clip.hdr_stats.max_cll} NITS` : ""}
                        </span>
                      ) : (
                        <span className="pill pill-sdr">SDR 10-BIT</span>
                      )}
                      <span
                        className="pill mono"
                        style={{
                          background: "rgba(11,12,15,0.8)",
                          color: "#cbd5e1",
                          border: "1px solid rgba(255,255,255,0.12)",
                        }}
                      >
                        {clip.height}p{clip.fps}
                      </span>
                    </div>

                    <div className="thumb-overlay-br mono">
                      {formatTimecode(clip.duration_ms)}
                    </div>
                  </div>

                  <div className="clip-card-body" style={{ paddingBottom: 4 }}>
                    <div className="clip-card-title">{clip.title}</div>
                  </div>
                </button>

                <div className="clip-card-body" style={{ paddingTop: 0 }}>
                  <div className="clip-card-meta">
                    <span className="telemetry-truncate">
                      {clip.game_name} · <span className="mono">{formatBytes(clip.file_size_bytes)}</span>
                    </span>
                    <div style={{ display: "flex", gap: 4, flexShrink: 0 }}>
                      <button
                        type="button"
                        className="btn btn-icon"
                        style={{ minWidth: 26, minHeight: 26, padding: 4 }}
                        title={clip.starred ? "Unstar clip" : "Star (protect from auto-cleanup)"}
                        aria-label={clip.starred ? "Unstar clip" : "Star clip"}
                        onClick={() => onToggleStar(clip)}
                      >
                        <Star
                          size={13}
                          fill={clip.starred ? "#fbbf24" : "none"}
                          color={clip.starred ? "#fbbf24" : "var(--text-secondary)"}
                        />
                      </button>
                      <button
                        type="button"
                        className="btn btn-icon btn-danger"
                        style={{ minWidth: 26, minHeight: 26, padding: 4 }}
                        title="Delete clip"
                        aria-label="Delete clip"
                        onClick={() =>
                          setConfirmDeleteId((cur) => (cur === clip.id ? null : clip.id))
                        }
                      >
                        <Trash2 size={13} />
                      </button>
                    </div>
                  </div>
                </div>

                {confirmDeleteId === clip.id && (
                  <div className="delete-confirm-bar" ref={confirmBarRef}>
                    <span style={{ color: "#fda4af", fontWeight: 600 }}>Delete MP4 from disk?</span>
                    <div style={{ display: "flex", gap: 6 }}>
                      <button
                        type="button"
                        className="btn"
                        style={{ padding: "3px 8px", fontSize: 11 }}
                        onClick={() => setConfirmDeleteId(null)}
                      >
                        Cancel
                      </button>
                      <button
                        type="button"
                        className="btn btn-danger"
                        style={{ padding: "3px 8px", fontSize: 11 }}
                        onClick={() => {
                          setConfirmDeleteId(null);
                          onDeleteClip(clip);
                        }}
                      >
                        Delete
                      </button>
                    </div>
                  </div>
                )}
              </article>
            ))}
          </div>
        )}
      </section>
    </div>
  );
}
