import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { useCallback, useEffect, useRef, useState } from "react";
import { ClipEditor } from "./components/ClipEditor";
import { ClipLibrary } from "./components/ClipLibrary";
import { SettingsModal } from "./components/SettingsModal";
import { SetupWizardModal } from "./components/SetupWizardModal";
import { TopBar } from "./components/TopBar";
import type {
  AppConfig,
  ClipRecord,
  DaemonTelemetry,
  HardwareCapabilities,
  PreparedEditorBundle,
  RecorderUiEvent,
  SettingsTab,
} from "./types";
import { exeEntryFileName } from "./types";

export function App() {
  const [mediaBaseUrl, setMediaBaseUrl] = useState("");
  const [telemetry, setTelemetry] = useState<DaemonTelemetry | null>(null);
  const [config, setConfig] = useState<AppConfig | null>(null);
  const [clips, setClips] = useState<ClipRecord[]>([]);
  const [storage, setStorage] = useState({ unstarred_bytes: 0, cap_gb: 50 });
  // Whether the storage figures have been read at least once (they are zeros until then).
  const [storageKnown, setStorageKnown] = useState(false);
  // Whether the clip list has been read at least once, and why the last read failed (null
  // when it worked). Until the first answer `clips` is empty without meaning "no clips".
  const [libraryLoaded, setLibraryLoaded] = useState(false);
  const [libraryError, setLibraryError] = useState<string | null>(null);
  const libraryErrorRef = useRef<string | null>(null);
  libraryErrorRef.current = libraryError;
  // True while a refresh the user asked for (Try Again, the refresh button, F5) is running.
  const [libraryRetrying, setLibraryRetrying] = useState(false);
  // Refreshes of the clip list overlap (a save, a focus change and a recorder event can
  // each start one), so their answers can arrive out of order. Numbered in starting order:
  // the last one started, the newest whose list is on screen, the newest that failed.
  const librarySeqRef = useRef({ started: 0, applied: 0, failed: 0 });

  const [filter, setFilter] = useState<string>("all");
  const [search, setSearch] = useState("");
  const [savingReplay, setSavingReplay] = useState(false);
  const [capturingTest, setCapturingTest] = useState(false);
  const [togglingReplay, setTogglingReplay] = useState(false);
  const [showSettings, setShowSettings] = useState(false);
  const [settingsInitialTab, setSettingsInitialTab] = useState<SettingsTab>("video");
  const [showWizard, setShowWizard] = useState(false);
  const autoOpenedWizardRef = useRef(false);

  const openSettings = useCallback((initialTab: SettingsTab = "video") => {
    setSettingsInitialTab(initialTab);
    setShowSettings(true);
  }, []);

  const [activeBundle, setActiveBundle] = useState<PreparedEditorBundle | null>(null);
  const activeBundleRef = useRef<PreparedEditorBundle | null>(null);
  activeBundleRef.current = activeBundle;
  const [thumbVersions, setThumbVersions] = useState<Record<string, number>>({});
  const [hardware, setHardware] = useState<HardwareCapabilities | null>(null);
  const [hardwareError, setHardwareError] = useState<string | null>(null);
  const [toast, setToast] = useState<string | null>(null);
  const toastTimerRef = useRef<number | null>(null);

  const showToast = useCallback((msg: string) => {
    if (toastTimerRef.current !== null) {
      window.clearTimeout(toastTimerRef.current);
    }
    setToast(msg);
    toastTimerRef.current = window.setTimeout(() => {
      setToast(null);
      toastTimerRef.current = null;
    }, 4500);
  }, []);

  useEffect(() => {
    return () => {
      if (toastTimerRef.current !== null) {
        window.clearTimeout(toastTimerRef.current);
      }
    };
  }, []);

  const refreshLibrary = useCallback(async () => {
    invoke<AppConfig>("get_config")
      .then((cfg) => {
        setConfig(cfg);
        if (!cfg.onboarding_completed && !autoOpenedWizardRef.current) {
          autoOpenedWizardRef.current = true;
          setShowWizard(true);
        }
      })
      .catch((e) => console.error(e));

    const seqs = librarySeqRef.current;
    const seq = ++seqs.started;
    // The list and the storage figures are read separately: the figures failing (they need
    // the settings file) must not be reported as the clip list failing.
    const [listResult, storageResult] = await Promise.allSettled([
      invoke<ClipRecord[]>("list_clips", {
        query: { hdr_only: false, starred_only: false },
      }),
      invoke<{ unstarred_bytes: number; cap_gb: number }>("get_storage_stats"),
    ]);

    if (listResult.status === "fulfilled") {
      // An older answer arriving late must not replace a newer list.
      if (seq < seqs.applied) return;
      seqs.applied = seq;
      const list = listResult.value;
      setClips(list);
      setLibraryLoaded(true);
      // A newer refresh has already failed: this list is the newest there is, and still
      // possibly out of date, so that failure stays on screen.
      if (seqs.failed < seq) setLibraryError(null);
      setActiveBundle((prev) => {
        if (!prev) return null;
        const updated = list.find((c) => c.id === prev.clip.id);
        return updated ? { ...prev, clip: updated } : prev;
      });
      if (storageResult.status === "fulfilled") {
        setStorage(storageResult.value);
        setStorageKnown(true);
      } else {
        // The last figures that were read stay (or the dash, if none were).
        console.error(storageResult.reason);
      }
    } else {
      console.error(listResult.reason);
      seqs.failed = Math.max(seqs.failed, seq);
      // The list on screen (if any) stays: it is the last one that was read. A failure
      // older than that list says nothing about it.
      if (seq > seqs.applied) setLibraryError(String(listResult.reason));
    }
  }, []);

  const reconcileAndRefresh = useCallback(
    async (force: boolean) => {
      try {
        const removed = await invoke<number>("reconcile_library", { force });
        // While the last read is shown as failed, every chance to read again is taken
        // (coming back to the window is one): the error would otherwise stay until asked.
        if (removed > 0 || force || libraryErrorRef.current !== null) {
          await refreshLibrary();
        }
      } catch (e) {
        console.warn("Library reconcile failed:", e);
        if (force || libraryErrorRef.current !== null) {
          await refreshLibrary();
        }
      }
    },
    [refreshLibrary]
  );

  const telemetryInFlightRef = useRef(false);
  const lastUnfocusedPollRef = useRef(0);
  const pollTelemetry = useCallback((force = false) => {
    if (document.hidden) return;
    if (!force && !document.hasFocus()) {
      const now = Date.now();
      if (now - lastUnfocusedPollRef.current < 3000) return;
      lastUnfocusedPollRef.current = now;
    }
    if (telemetryInFlightRef.current) return;
    telemetryInFlightRef.current = true;
    invoke<DaemonTelemetry>("get_daemon_telemetry")
      .then(setTelemetry)
      .catch((e) => console.error(e))
      .finally(() => {
        telemetryInFlightRef.current = false;
      });
  }, []);

  useEffect(() => {
    let mounted = true;
    (async () => {
      try {
        const baseUrl = await invoke<string>("get_media_base_url");
        if (mounted) setMediaBaseUrl(baseUrl);
      } catch (e) {
        console.error(e);
      }
      if (mounted) {
        await refreshLibrary();
        void reconcileAndRefresh(false);
        pollTelemetry(true);
        invoke<HardwareCapabilities>("get_system_hardware")
          .then((hw) => {
            if (mounted) {
              setHardware(hw);
              setHardwareError(null);
            }
          })
          .catch((e) => {
            if (mounted) setHardwareError(String(e));
          });
      }
    })();

    const timer = window.setInterval(() => pollTelemetry(false), 1200);
    const onVisibility = () => {
      if (!document.hidden && document.hasFocus()) {
        pollTelemetry(true);
        if (!activeBundleRef.current) {
          void reconcileAndRefresh(false);
        }
      }
    };
    const onFocus = () => {
      // Gentle compositor wakeup after DWM/fullscreen game transitions on multi-monitor setups
      document.documentElement.style.transform = "translateZ(0)";
      window.requestAnimationFrame(() => {
        document.documentElement.style.transform = "";
      });
      pollTelemetry(true);
      if (!activeBundleRef.current) {
        void reconcileAndRefresh(false);
      }
    };
    document.addEventListener("visibilitychange", onVisibility);
    window.addEventListener("focus", onFocus);

    return () => {
      mounted = false;
      window.clearInterval(timer);
      document.removeEventListener("visibilitychange", onVisibility);
      window.removeEventListener("focus", onFocus);
    };
  }, [refreshLibrary, reconcileAndRefresh, pollTelemetry]);

  useEffect(() => {
    const unlistenReconcilePromise = listen<number>("library-reconciled", () => {
      void refreshLibrary();
    });
    const unlistenPromise = listen<RecorderUiEvent>("recorder-event", (event) => {
      const ev = event.payload;
      if (ev.kind === "replay_saved") {
        showToast(`Replay saved: ${ev.game_name} (${(ev.duration_ms / 1000).toFixed(1)}s)`);
        refreshLibrary();
      } else if (ev.kind === "thumbnail_ready") {
        setClips((prev) =>
          prev.map((c) =>
            c.id === ev.clip_id ? { ...c, thumbnail_path: ev.thumbnail_path } : c
          )
        );
        setThumbVersions((prev) => ({
          ...prev,
          [ev.clip_id]: (prev[ev.clip_id] ?? 0) + 1,
        }));
      } else if (ev.kind === "screenshot_saved") {
        showToast(`Screenshot saved: ${ev.game_name}${ev.is_hdr ? " (HDR)" : ""}`);
      } else if (ev.kind === "marker_dropped") {
        showToast(`Highlight pin dropped: ${ev.label}`);
      } else if (ev.kind === "manual_record_toggled") {
        pollTelemetry(true);
        if (!ev.recording) {
          refreshLibrary();
          showToast("Manual recording finalized!");
        } else {
          showToast("Manual recording started.");
        }
      } else if (ev.kind === "replay_toggled") {
        pollTelemetry(true);
        refreshLibrary();
        showToast(
          ev.enabled
            ? "Instant Replay ON — ready (Game-Only Standby until a game starts)"
            : "Instant Replay OFF — 0% GPU/CPU/disk"
        );
      } else if (ev.kind === "status_changed") {
        pollTelemetry(true);
      } else if (ev.kind === "pipeline_error") {
        showToast(`Capture notice: ${ev.message}`);
      }
    });
    return () => {
      unlistenReconcilePromise.then((unlisten) => unlisten());
      unlistenPromise.then((unlisten) => unlisten());
    };
  }, [pollTelemetry, refreshLibrary, showToast]);

  const handleToggleReplay = async (enabled: boolean) => {
    setTogglingReplay(true);
    try {
      await invoke("daemon_set_replay_enabled", { enabled });
      pollTelemetry(true);
      await refreshLibrary();
    } catch (e) {
      showToast(String(e));
    } finally {
      setTogglingReplay(false);
    }
  };

  const handleSaveReplay = async () => {
    setSavingReplay(true);
    try {
      await invoke<string>("daemon_save_replay", { durationSecs: null });
      showToast("Instant replay saved!");
      await refreshLibrary();
    } catch (e) {
      showToast(String(e));
    } finally {
      setSavingReplay(false);
    }
  };

  const handleCaptureTestClip = async () => {
    setCapturingTest(true);
    showToast("Capturing 4-second GPU test clip...");
    try {
      await invoke<string>("capture_test_clip");
      showToast("4-second test clip captured!");
      await refreshLibrary();
      pollTelemetry(true);
    } catch (e) {
      showToast(`Test capture failed: ${e}`);
    } finally {
      setCapturingTest(false);
    }
  };

  const handleTogglePause = async () => {
    if (!telemetry) return;
    const nextPaused = telemetry.state !== "paused";
    try {
      await invoke("daemon_set_paused", { paused: nextPaused });
      showToast(nextPaused ? "Capture paused." : "Capture resumed.");
      pollTelemetry(true);
    } catch (e) {
      showToast(String(e));
    }
  };

  const handleDropMarker = async () => {
    try {
      await invoke("daemon_drop_marker", { label: null });
      showToast("Highlight pin dropped!");
    } catch (e) {
      showToast(String(e));
    }
  };

  const handleToggleManualRecord = async () => {
    try {
      await invoke("daemon_toggle_manual_record");
      pollTelemetry(true);
      await refreshLibrary();
    } catch (e) {
      showToast(String(e));
    }
  };

  const handleIgnoreGameExe = async (exeName: string) => {
    try {
      await invoke("ignore_game_exe", { exeName });
      showToast(
        `Ignored "${exeEntryFileName(exeName)}" — returning to 0% GPU Standby. Undo under Settings > Video > Advanced.`
      );
      // The recorder changed the lists in the settings. Without this, Settings would open
      // on the old lists (no entry to undo) and saving there would write them back.
      invoke<AppConfig>("get_config")
        .then(setConfig)
        .catch(() => {});
      pollTelemetry(true);
      await refreshLibrary();
    } catch (e) {
      showToast(`Failed to ignore app: ${e}`);
    }
  };

  const handleOpenClip = async (clip: ClipRecord) => {
    try {
      const bundle = await invoke<PreparedEditorBundle>("prepare_clip_editor", {
        clipId: clip.id,
      });
      setActiveBundle(bundle);
    } catch (e) {
      showToast(`Failed to open editor: ${e}`);
    }
  };

  return (
    <div className="app-shell">
      <TopBar
        telemetry={telemetry}
        savingReplay={savingReplay}
        togglingReplay={togglingReplay}
        onToggleReplay={handleToggleReplay}
        onSaveReplay={handleSaveReplay}
        onTogglePause={handleTogglePause}
        onDropMarker={handleDropMarker}
        onToggleManualRecord={handleToggleManualRecord}
        onOpenFolder={() =>
          invoke("open_clips_folder").catch((e) => showToast(String(e)))
        }
        onOpenSettings={() => openSettings("video")}
      />

      {activeBundle && config ? (
        <ClipEditor
          key={activeBundle.clip.id}
          bundle={activeBundle}
          config={config}
          onBack={() => {
            setActiveBundle(null);
            refreshLibrary();
          }}
          onClipChanged={refreshLibrary}
          onExportChoicesRemembered={(choices) =>
            setConfig((c) => (c ? { ...c, export_choices: choices } : c))
          }
          onClipUpdated={(updated) => {
            setActiveBundle((prev) => (prev ? { ...prev, clip: updated } : null));
            setThumbVersions((prev) => ({
              ...prev,
              [updated.id]: (prev[updated.id] ?? 0) + 1,
            }));
            refreshLibrary();
          }}
          onOpenSettings={openSettings}
          onNotify={showToast}
        />
      ) : (
        <ClipLibrary
          clips={clips}
          libraryLoaded={libraryLoaded}
          libraryError={libraryError}
          libraryRetrying={libraryRetrying}
          storageKnown={storageKnown}
          mediaBaseUrl={mediaBaseUrl}
          thumbVersions={thumbVersions}
          telemetry={telemetry}
          config={config}
          hardware={hardware}
          hardwareError={hardwareError}
          capturingTest={capturingTest}
          togglingReplay={togglingReplay}
          selectedFilter={filter}
          search={search}
          unstarredBytes={storage.unstarred_bytes}
          capGb={storage.cap_gb}
          onFilterChange={setFilter}
          onSearchChange={setSearch}
          onOpenClip={handleOpenClip}
          onRefreshLibrary={() => {
            if (libraryRetrying) return;
            setLibraryRetrying(true);
            void reconcileAndRefresh(true).finally(() => setLibraryRetrying(false));
          }}
          onOpenSettings={() => openSettings("video")}
          onToggleStar={async (clip) => {
            try {
              await invoke("star_clip", { clipId: clip.id, starred: !clip.starred });
              await refreshLibrary();
            } catch (e) {
              showToast(String(e));
            }
          }}
          onDeleteClip={async (clip) => {
            try {
              await invoke("delete_clip", { clipId: clip.id });
              showToast(`Deleted "${clip.title}".`);
              await refreshLibrary();
            } catch (e) {
              showToast(`Delete failed: ${e}`);
            }
          }}
          onPruneStorage={async () => {
            try {
              const count = await invoke<number>("prune_unstarred");
              showToast(
                count > 0 ? `Cleaned ${count} old unstarred clip(s).` : "Storage is within cap."
              );
              await refreshLibrary();
            } catch (e) {
              showToast(String(e));
            }
          }}
          onCaptureTestClip={handleCaptureTestClip}
          onToggleReplay={handleToggleReplay}
          onIgnoreGameExe={handleIgnoreGameExe}
        />
      )}

      {showSettings && config && (
        <SettingsModal
          config={config}
          initialTab={settingsInitialTab}
          onClose={() => setShowSettings(false)}
          onSave={async (newCfg) => {
            await invoke("update_config", { config: newCfg });
            setConfig(newCfg);
            pollTelemetry(true);
            showToast("Settings saved & applied.");
          }}
          onOpenWizard={() => setShowWizard(true)}
        />
      )}

      {showWizard && config && (
        <SetupWizardModal
          config={config}
          replayEnabled={telemetry?.replay_enabled ?? config.replay_enabled}
          onClose={() => {
            setShowWizard(false);
            // Closing the first-run wizard counts as "seen": without this it re-opened
            // every time the window was opened from the tray. Only that one flag is
            // written: a whole-config save from here would also rewrite autostart.
            if (!config.onboarding_completed) {
              invoke("mark_onboarding_completed")
                .then(() => setConfig((c) => (c ? { ...c, onboarding_completed: true } : c)))
                .catch(() => {});
            }
          }}
          onComplete={async (finalCfg, captureTestAfter) => {
            await invoke("update_config", { config: finalCfg });
            setConfig(finalCfg);
            setShowWizard(false);
            if (captureTestAfter) {
              await handleCaptureTestClip();
            } else {
              showToast("LumaClip setup complete!");
              pollTelemetry(true);
            }
          }}
        />
      )}

      {toast && (
        <div
          role="status"
          aria-live="polite"
          style={{
            position: "fixed",
            bottom: 18,
            right: 18,
            background: "var(--bg-elevated)",
            border: "1px solid var(--accent-cyan)",
            color: "var(--text-primary)",
            padding: "9px 14px",
            borderRadius: 8,
            fontSize: 12.5,
            boxShadow: "0 10px 30px rgba(0,0,0,0.55)",
            zIndex: 100,
            maxWidth: 460,
          }}
        >
          {toast}
        </div>
      )}
    </div>
  );
}
